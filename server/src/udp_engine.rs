//! Encrypted UDP data plane & session manager.
//! Runs ONE shared AudioCapture -> ONE OpusEncoder -> fans out ChaCha20-Poly1305 AEAD packets
//! to up to MAX_CLIENTS simultaneously, tracks RTT/loss from heartbeats, and expires dead clients.

use crate::audio_capture::{AudioCapture, CapturedFrame};
use crate::dsp::{DspControls, DspProcessor};
use crate::opus_codec::{Encoder, MAX_PACKET_BYTES};
use crate::protocol::{
    open_packet_with_cipher, seal_packet_with_cipher, Heartbeat, PacketHeader, ReplayWindow,
    DIR_C2S, DIR_S2C, FLAG_AUDIO, FLAG_DISCONNECT, FLAG_HEARTBEAT, FLAG_SILENCE, MAX_SEQ,
};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{info, warn};

pub const MAX_CLIENTS: usize = 16;
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct ClientSnapshot {
    pub session_id: u32,
    pub device_id: String,
    pub device_name: String,
    pub addr: Option<SocketAddr>,
    pub rx_lost: u32,
    pub jitter_ms: u16,
    pub buffer_ms: u16,
    pub connected_secs: u64,
}

struct SessionEntry {
    session_id: u32,
    device_id: String,
    device_name: String,
    cipher: Arc<ChaCha20Poly1305>,
    addr: Option<SocketAddr>,
    s2c_seq: u32,
    c2s_replay: ReplayWindow,
    last_seen: Instant,
    created_at: Instant,
    rx_lost: u32,
    jitter_ms: u16,
    buffer_ms: u16,
}

pub struct SessionManager {
    sessions: Mutex<HashMap<u32, SessionEntry>>,
    /// When `Some(device_id)`, only that device receives audio; others receive silence keepalives.
    solo_device_id: Mutex<Option<String>>,
    max_clients: usize,
    start_instant: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterSessionError {
    CapacityReached,
    SessionIdCollision,
}

impl SessionManager {
    pub fn new(max_clients: usize) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            solo_device_id: Mutex::new(None),
            max_clients,
            start_instant: Instant::now(),
        }
    }

    pub fn set_solo_device(&self, device_id: Option<String>) {
        if let Ok(mut g) = self.solo_device_id.lock() {
            *g = device_id;
        }
    }

    pub fn solo_device(&self) -> Option<String> {
        self.solo_device_id.lock().ok().and_then(|g| g.clone())
    }

    pub fn timestamp_us(&self) -> u32 {
        (self.start_instant.elapsed().as_micros() & 0xFFFF_FFFF) as u32
    }

    pub fn register_session(
        &self,
        session_id: u32,
        device_id: String,
        device_name: String,
        mut key: [u8; 32],
    ) -> Result<(), RegisterSessionError> {
        let cipher = Arc::new(ChaCha20Poly1305::new((&key).into()));
        key.fill(0);
        let mut map = self.sessions.lock().unwrap();
        if map.contains_key(&session_id) {
            return Err(RegisterSessionError::SessionIdCollision);
        }
        let has_existing_for_device = map.values().any(|s| s.device_id == device_id);
        if !has_existing_for_device && map.len() >= self.max_clients {
            return Err(RegisterSessionError::CapacityReached);
        }
        map.retain(|_, s| s.device_id != device_id);
        let now = Instant::now();
        map.insert(
            session_id,
            SessionEntry {
                session_id,
                device_id,
                device_name,
                cipher,
                addr: None,
                s2c_seq: 0,
                c2s_replay: ReplayWindow::new(),
                last_seen: now,
                created_at: now,
                rx_lost: 0,
                jitter_ms: 0,
                buffer_ms: 0,
            },
        );
        Ok(())
    }

    pub fn remove_session(&self, session_id: u32) {
        self.sessions.lock().unwrap().remove(&session_id);
    }

    pub fn remove_device_with_disconnect(&self, device_id: &str) -> Vec<(SocketAddr, Vec<u8>)> {
        let ts = self.timestamp_us();
        let mut map = self.sessions.lock().unwrap();
        let mut bye = Vec::new();
        map.retain(|sid, s| {
            if s.device_id == device_id {
                if let Some(addr) = s.addr {
                    let hdr = PacketHeader {
                        flags: FLAG_DISCONNECT,
                        session_id: *sid,
                        seq: s.s2c_seq,
                        timestamp_us: ts,
                    };
                    if let Ok(wire) = seal_packet_with_cipher(&s.cipher, DIR_S2C, &hdr, &[]) {
                        bye.push((addr, wire));
                    }
                }
                false
            } else {
                true
            }
        });
        bye
    }

    pub fn remove_device(&self, device_id: &str) -> Vec<(u32, Option<SocketAddr>)> {
        let mut map = self.sessions.lock().unwrap();
        let mut removed = Vec::new();
        map.retain(|sid, s| {
            if s.device_id == device_id {
                removed.push((*sid, s.addr));
                false
            } else {
                true
            }
        });
        removed
    }

    /// Sends encrypted FLAG_DISCONNECT to ALL active clients and clears sessions so every
    /// phone/tablet immediately auto-reconnects via /api/reconnect and re-syncs to seq = 0 together.
    pub fn resync_all(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        let ts = self.timestamp_us();
        let mut map = self.sessions.lock().unwrap();
        let mut bye = Vec::with_capacity(map.len());
        for (sid, s) in map.drain() {
            if let Some(addr) = s.addr {
                let hdr = PacketHeader {
                    flags: FLAG_DISCONNECT,
                    session_id: sid,
                    seq: s.s2c_seq,
                    timestamp_us: ts,
                };
                if let Ok(wire) = seal_packet_with_cipher(&s.cipher, DIR_S2C, &hdr, &[]) {
                    bye.push((addr, wire));
                }
            }
        }
        bye
    }

    /// Returns total new losses reported across all clients (delta since last check).
    pub fn total_rx_lost(&self) -> u64 {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.rx_lost as u64)
            .sum()
    }

    pub fn count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    pub fn max_clients(&self) -> usize {
        self.max_clients
    }

    pub fn snapshot(&self) -> Vec<ClientSnapshot> {
        let map = self.sessions.lock().unwrap();
        let now = Instant::now();
        let mut out: Vec<_> = map
            .values()
            .map(|s| ClientSnapshot {
                session_id: s.session_id,
                device_id: s.device_id.clone(),
                device_name: s.device_name.clone(),
                addr: s.addr,
                rx_lost: s.rx_lost,
                jitter_ms: s.jitter_ms,
                buffer_ms: s.buffer_ms,
                connected_secs: now.duration_since(s.created_at).as_secs(),
            })
            .collect();
        out.sort_by_key(|c| c.session_id);
        out
    }

    fn expire_stale(&self) {
        let mut map = self.sessions.lock().unwrap();
        let now = Instant::now();
        map.retain(|sid, s| {
            let alive = now.duration_since(s.last_seen) <= CLIENT_TIMEOUT;
            if !alive {
                info!("Expired inactive client session {sid} ({})", s.device_name);
            }
            alive
        });
    }

    /// Seals a frame for every active session with a known UDP address.
    /// Respects `solo_device_id` (routed device gets FLAG_AUDIO; others get FLAG_SILENCE keepalive).
    fn fanout(&self, flags: u8, payload: &[u8]) -> Vec<(SocketAddr, Vec<u8>)> {
        let solo = self.solo_device();
        let ts = self.timestamp_us();
        let mut map = self.sessions.lock().unwrap();
        let mut packets = Vec::with_capacity(map.len());
        let mut expired = Vec::new();

        for (sid, s) in map.iter_mut() {
            let Some(addr) = s.addr else { continue };
            if s.s2c_seq >= MAX_SEQ {
                let hdr = PacketHeader {
                    flags: FLAG_DISCONNECT,
                    session_id: *sid,
                    seq: s.s2c_seq,
                    timestamp_us: ts,
                };
                if let Ok(wire) = seal_packet_with_cipher(&s.cipher, DIR_S2C, &hdr, &[]) {
                    packets.push((addr, wire));
                }
                expired.push(*sid);
                continue;
            }
            let routed_flags = if flags == FLAG_AUDIO
                && solo.as_deref().is_some_and(|target| target != s.device_id)
            {
                FLAG_SILENCE
            } else {
                flags
            };
            let routed_payload = if routed_flags == FLAG_SILENCE {
                &[][..]
            } else {
                payload
            };
            let hdr = PacketHeader {
                flags: routed_flags,
                session_id: *sid,
                seq: s.s2c_seq,
                timestamp_us: ts,
            };
            s.s2c_seq = s.s2c_seq.wrapping_add(1);
            if let Ok(wire) = seal_packet_with_cipher(&s.cipher, DIR_S2C, &hdr, routed_payload) {
                packets.push((addr, wire));
            }
        }
        for sid in expired {
            map.remove(&sid);
        }
        packets
    }

    /// Processes an incoming C->S UDP datagram (heartbeat or disconnect).
    /// Decrypts OUTSIDE the global mutex so unauthenticated floods cannot stall audio fanout.
    fn handle_incoming(&self, datagram: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
        if datagram.len() < 16 {
            return None;
        }
        let session_id = u32::from_be_bytes([datagram[4], datagram[5], datagram[6], datagram[7]]);
        let cipher = {
            let map = self.sessions.lock().unwrap();
            Arc::clone(&map.get(&session_id)?.cipher)
        };
        let (hdr, plain) = open_packet_with_cipher(&cipher, DIR_C2S, datagram).ok()?;
        if hdr.session_id != session_id {
            return None;
        }
        let ts = self.timestamp_us();
        let mut map = self.sessions.lock().unwrap();
        let s = map.get_mut(&session_id)?;
        if !s.c2s_replay.check_and_record(hdr.seq) {
            return None;
        }

        s.addr = Some(from);
        s.last_seen = Instant::now();

        match hdr.flags {
            FLAG_HEARTBEAT => {
                if let Ok(hb) = Heartbeat::decode(&plain) {
                    s.rx_lost = hb.rx_lost;
                    s.jitter_ms = hb.jitter_ms;
                    s.buffer_ms = hb.buffer_ms;
                    if s.s2c_seq < MAX_SEQ {
                        let reply_hdr = PacketHeader {
                            flags: FLAG_HEARTBEAT,
                            session_id,
                            seq: s.s2c_seq,
                            timestamp_us: ts,
                        };
                        s.s2c_seq = s.s2c_seq.wrapping_add(1);
                        return seal_packet_with_cipher(&s.cipher, DIR_S2C, &reply_hdr, &plain).ok();
                    }
                }
                None
            }
            FLAG_DISCONNECT => {
                info!("Client disconnected cleanly: {}", s.device_name);
                map.remove(&session_id);
                None
            }
            _ => None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_udp_engine(
    socket: Arc<UdpSocket>,
    sessions: Arc<SessionManager>,
    mut capture: Box<dyn AudioCapture>,
    bitrate_bps: u32,
    frame_ms: u16,
    streaming_enabled: Arc<AtomicBool>,
    dsp_controls: Arc<DspControls>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    // Tight queue (6 frames) + stale-frame drain below guarantees delay never builds up on laptop
    let (cap_tx, mut cap_rx) = mpsc::channel::<CapturedFrame>(6);
    capture.start(cap_tx, Arc::clone(&stop))?;

    let sock_rx = Arc::clone(&socket);
    let sess_rx = Arc::clone(&sessions);
    let stop_rx = Arc::clone(&stop);
    let rx_task = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while !stop_rx.load(Ordering::Relaxed) {
            match tokio::time::timeout(Duration::from_millis(250), sock_rx.recv_from(&mut buf)).await {
                Ok(Ok((len, from))) => {
                    if let Some(reply) = sess_rx.handle_incoming(&buf[..len], from) {
                        let _ = sock_rx.send_to(&reply, from).await;
                    }
                }
                Ok(Err(e)) => {
                    warn!("UDP recv error: {e}");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(_) => {}
            }
        }
    });

    let mut encoder = Encoder::new(bitrate_bps, frame_ms)?;
    dsp_controls.set_target_bitrate(bitrate_bps);
    let mut dsp = DspProcessor::new();
    let mut last_spatial_mode = dsp_controls.spatial_mode();
    let mut opus_buf = [0u8; MAX_PACKET_BYTES];
    let mut expiry_tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_total_lost: u64 = 0;
    let mut last_target_br = bitrate_bps;
    let mut min_adaptive_br = bitrate_bps.min(96_000);
    let mut current_bitrate = bitrate_bps;
    let mut current_loss_perc: u8 = 12;
    let mut clean_seconds: u32 = 0;

    while !stop.load(Ordering::Relaxed) {
        tokio::select! {
            _ = expiry_tick.tick() => {
                sessions.expire_stale();
                let desired_br = dsp_controls.target_bitrate();
                if desired_br != last_target_br {
                    last_target_br = desired_br;
                    min_adaptive_br = desired_br.min(96_000);
                    current_bitrate = desired_br;
                    let _ = encoder.set_bitrate(current_bitrate);
                }
                if sessions.count() == 0 {
                    last_total_lost = 0;
                    clean_seconds = 0;
                    if current_bitrate != desired_br || current_loss_perc != 12 {
                        current_bitrate = desired_br;
                        current_loss_perc = 12;
                        let _ = encoder.set_bitrate(current_bitrate);
                        let _ = encoder.set_packet_loss_perc(current_loss_perc);
                    }
                    continue;
                }
                let total_lost = sessions.total_rx_lost();
                if total_lost > last_total_lost {
                    clean_seconds = 0;
                    let delta = total_lost - last_total_lost;
                    let next_loss = if delta >= 5 { 25 } else { 18 };
                    if next_loss != current_loss_perc {
                        let _ = encoder.set_packet_loss_perc(next_loss);
                        current_loss_perc = next_loss;
                    }
                    let next_br = current_bitrate.saturating_sub(16_000).max(min_adaptive_br);
                    if next_br != current_bitrate {
                        let _ = encoder.set_bitrate(next_br);
                        current_bitrate = next_br;
                        info!("Adaptive QoS: hotspot loss +{delta}/s -> bitrate {}k, FEC {current_loss_perc}%", current_bitrate / 1000);
                    }
                } else {
                    clean_seconds += 1;
                    if clean_seconds >= 8 && (current_bitrate < desired_br || current_loss_perc > 12) {
                        clean_seconds = 0;
                        current_bitrate = current_bitrate.saturating_add(16_000).min(desired_br);
                        current_loss_perc = current_loss_perc.saturating_sub(3).max(12);
                        let _ = encoder.set_bitrate(current_bitrate);
                        let _ = encoder.set_packet_loss_perc(current_loss_perc);
                    }
                }
                last_total_lost = total_lost;
            }
            maybe_frame = cap_rx.recv() => {
                let Some(mut frame) = maybe_frame else { break; };
                while cap_rx.len() > 2 {
                    if let Ok(newer) = cap_rx.try_recv() {
                        frame = newer;
                    } else {
                        break;
                    }
                }
                if !streaming_enabled.load(Ordering::Relaxed) || sessions.count() == 0 {
                    dsp.reset();
                    dsp_controls.store_peaks(0, 0);
                    continue;
                }
                let packets = match frame {
                    CapturedFrame::Pcm(mut pcm) => {
                        let mode = dsp_controls.spatial_mode();
                        let eq = dsp_controls.eq_preset();
                        if mode != last_spatial_mode {
                            dsp.reset();
                            last_spatial_mode = mode;
                        }
                        let boost = dsp_controls.boost_pct();
                        let (pl, pr) = dsp.process_with_eq(&mut pcm, mode, eq, boost);
                        dsp_controls.store_peaks(pl, pr);
                        match encoder.encode(&pcm, &mut opus_buf) {
                            Ok(n) => sessions.fanout(FLAG_AUDIO, &opus_buf[..n]),
                            Err(e) => {
                                warn!("Opus encode error: {e}");
                                continue;
                            }
                        }
                    }
                    CapturedFrame::Silence => {
                        dsp.reset();
                        dsp_controls.store_peaks(0, 0);
                        sessions.fanout(FLAG_SILENCE, &[])
                    }
                };
                for (addr, wire) in packets {
                    let _ = socket.try_send_to(&wire, addr);
                }
            }
        }
    }

    rx_task.abort();
    Ok(())
}
