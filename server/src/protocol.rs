//! DuoSound v2 wire protocol: fixed 16-byte header, ChaCha20-Poly1305 AEAD,
//! deterministic nonces, 64-bit sliding replay window, heartbeat, discovery beacon, and QR URI.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAGIC: [u8; 2] = *b"DS";
pub const VERSION: u8 = 0x02;
pub const HEADER_LEN: usize = 16;
pub const TAG_LEN: usize = 16;
pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;

pub const FLAG_AUDIO: u8 = 0x01;
pub const FLAG_SILENCE: u8 = 0x02;
pub const FLAG_HEARTBEAT: u8 = 0x03;
pub const FLAG_DISCONNECT: u8 = 0x04;

pub const DIR_S2C: u8 = 0x01;
pub const DIR_C2S: u8 = 0x02;

/// Force session key rotation before u32 seq can ever wrap.
pub const MAX_SEQ: u32 = u32::MAX - 1000;

pub const DEFAULT_TCP_PORT: u16 = 65530;
pub const DEFAULT_UDP_PORT: u16 = 65531;
pub const DEFAULT_BEACON_PORT: u16 = 65532;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("packet too short ({0} bytes)")]
    TooShort(usize),
    #[error("invalid magic bytes")]
    BadMagic,
    #[error("unsupported protocol version {0}")]
    BadVersion(u8),
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD authentication failed")]
    DecryptFailed,
    #[error("invalid heartbeat length ({0} bytes)")]
    BadHeartbeatLen(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub flags: u8,
    pub session_id: u32,
    pub seq: u32,
    pub timestamp_us: u32,
}

impl PacketHeader {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = VERSION;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.session_id.to_be_bytes());
        out[8..12].copy_from_slice(&self.seq.to_be_bytes());
        out[12..16].copy_from_slice(&self.timestamp_us.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < HEADER_LEN {
            return Err(ProtocolError::TooShort(bytes.len()));
        }
        if bytes[0..2] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        if bytes[2] != VERSION {
            return Err(ProtocolError::BadVersion(bytes[2]));
        }
        let session_id = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let seq = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let timestamp_us = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        Ok(Self {
            flags: bytes[3],
            session_id,
            seq,
            timestamp_us,
        })
    }
}

/// Deterministic 12-byte nonce: [direction, 0, 0, 0, seq_u64_be].
/// Unique per (key, direction, seq); UDP keys rotate on every pair/reconnect.
pub fn build_nonce(dir: u8, seq: u32) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[0] = dir;
    nonce[4..12].copy_from_slice(&(seq as u64).to_be_bytes());
    nonce
}

pub fn seal_packet_with_cipher(
    cipher: &ChaCha20Poly1305,
    dir: u8,
    header: &PacketHeader,
    payload: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let aad = header.encode();
    let nonce_bytes = build_nonce(dir, header.seq);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(
            nonce,
            Payload {
                msg: payload,
                aad: &aad,
            },
        )
        .map_err(|_| ProtocolError::EncryptFailed)?;
    let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn seal_packet(
    key: &[u8; KEY_LEN],
    dir: u8,
    header: &PacketHeader,
    payload: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let cipher = ChaCha20Poly1305::new(key.into());
    seal_packet_with_cipher(&cipher, dir, header, payload)
}

pub fn open_packet_with_cipher(
    cipher: &ChaCha20Poly1305,
    dir: u8,
    datagram: &[u8],
) -> Result<(PacketHeader, Vec<u8>), ProtocolError> {
    if datagram.len() < HEADER_LEN + TAG_LEN {
        return Err(ProtocolError::TooShort(datagram.len()));
    }
    let header = PacketHeader::decode(&datagram[..HEADER_LEN])?;
    let aad = &datagram[..HEADER_LEN];
    let nonce_bytes = build_nonce(dir, header.seq);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let plain = cipher
        .decrypt(
            nonce,
            Payload {
                msg: &datagram[HEADER_LEN..],
                aad,
            },
        )
        .map_err(|_| ProtocolError::DecryptFailed)?;
    Ok((header, plain))
}

pub fn open_packet(
    key: &[u8; KEY_LEN],
    dir: u8,
    datagram: &[u8],
) -> Result<(PacketHeader, Vec<u8>), ProtocolError> {
    let cipher = ChaCha20Poly1305::new(key.into());
    open_packet_with_cipher(&cipher, dir, datagram)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    pub client_ts_ms: u64,
    pub rx_lost: u32,
    pub jitter_ms: u16,
    pub buffer_ms: u16,
}

impl Heartbeat {
    pub const LEN: usize = 16;

    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0..8].copy_from_slice(&self.client_ts_ms.to_be_bytes());
        out[8..12].copy_from_slice(&self.rx_lost.to_be_bytes());
        out[12..14].copy_from_slice(&self.jitter_ms.to_be_bytes());
        out[14..16].copy_from_slice(&self.buffer_ms.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != Self::LEN {
            return Err(ProtocolError::BadHeartbeatLen(bytes.len()));
        }
        Ok(Self {
            client_ts_ms: u64::from_be_bytes(bytes[0..8].try_into().unwrap()),
            rx_lost: u32::from_be_bytes(bytes[8..12].try_into().unwrap()),
            jitter_ms: u16::from_be_bytes(bytes[12..14].try_into().unwrap()),
            buffer_ms: u16::from_be_bytes(bytes[14..16].try_into().unwrap()),
        })
    }
}

/// 64-bit sliding anti-replay window. Rejects duplicates and packets > 63 behind head.
#[derive(Debug, Default, Clone)]
pub struct ReplayWindow {
    initialized: bool,
    head: u32,
    bitmap: u64,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_and_record(&mut self, seq: u32) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.head = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.head {
            let diff = seq - self.head;
            self.bitmap = if diff >= 64 {
                1
            } else {
                (self.bitmap << diff) | 1
            };
            self.head = seq;
            true
        } else {
            let diff = self.head - seq;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if (self.bitmap & mask) != 0 {
                return false;
            }
            self.bitmap |= mask;
            true
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryBeacon {
    pub v: u8,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub udp_port: u16,
    pub cert_fp: String,
}

pub fn build_qr_uri(host: &str, tcp_port: u16, udp_port: u16, code: &str, cert_fp: &str) -> String {
    format!(
        "duosound://pair?v=2&host={host}&port={tcp_port}&udp={udp_port}&code={code}&fp={cert_fp}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trip_and_tamper_rejection() {
        let key = [0x42u8; KEY_LEN];
        let hdr = PacketHeader {
            flags: FLAG_AUDIO,
            session_id: 0xDEADBEEF,
            seq: 17,
            timestamp_us: 123456,
        };
        let payload = b"opus-frame-bytes";
        let wire = seal_packet(&key, DIR_S2C, &hdr, payload).unwrap();
        let (got_hdr, got_payload) = open_packet(&key, DIR_S2C, &wire).unwrap();
        assert_eq!(got_hdr, hdr);
        assert_eq!(got_payload, payload);

        // Wrong direction rejected
        assert_eq!(open_packet(&key, DIR_C2S, &wire), Err(ProtocolError::DecryptFailed));

        // Tampered header rejected
        let mut bad_hdr = wire.clone();
        bad_hdr[3] ^= 0x01;
        assert_eq!(open_packet(&key, DIR_S2C, &bad_hdr), Err(ProtocolError::DecryptFailed));

        // Tampered ciphertext rejected
        let mut bad_ct = wire.clone();
        bad_ct[16] ^= 0x80;
        assert_eq!(open_packet(&key, DIR_S2C, &bad_ct), Err(ProtocolError::DecryptFailed));

        // Bad magic / version rejected
        let mut bad_magic = wire.clone();
        bad_magic[0] = b'X';
        assert_eq!(open_packet(&key, DIR_S2C, &bad_magic), Err(ProtocolError::BadMagic));

        let mut bad_ver = wire;
        bad_ver[2] = 99;
        assert_eq!(open_packet(&key, DIR_S2C, &bad_ver), Err(ProtocolError::BadVersion(99)));
    }

    #[test]
    fn replay_window_handles_dups_reorder_and_jump() {
        let mut w = ReplayWindow::new();
        assert!(w.check_and_record(10));
        assert!(!w.check_and_record(10));
        assert!(w.check_and_record(12));
        assert!(w.check_and_record(11));
        assert!(!w.check_and_record(11));
        assert!(w.check_and_record(100));
        assert!(!w.check_and_record(36)); // 64 behind head
        assert!(w.check_and_record(37));  // 63 behind head
    }

    #[test]
    fn heartbeat_round_trip() {
        let hb = Heartbeat {
            client_ts_ms: 9_876_543_210,
            rx_lost: 3,
            jitter_ms: 14,
            buffer_ms: 40,
        };
        assert_eq!(Heartbeat::decode(&hb.encode()).unwrap(), hb);
        assert_eq!(
            Heartbeat::decode(&[0u8; 4]),
            Err(ProtocolError::BadHeartbeatLen(4))
        );
    }

    #[test]
    fn qr_uri_format_matches_spec() {
        let u = build_qr_uri("10.221.154.79", 65530, 65531, "AB23CD", "FP_XYZ");
        assert_eq!(
            u,
            "duosound://pair?v=2&host=10.221.154.79&port=65530&udp=65531&code=AB23CD&fp=FP_XYZ"
        );
    }
}
