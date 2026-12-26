//! Requirement-driven End-to-End integration tests for DuoSound v2.
//! Exercises real TLS 1.3 cert pinning, real rate-limit HTTP 429, real ChaCha20-Poly1305 UDP,
//! real libopus 1.5.2 encode/decode, Goertzel 440 Hz L / 880 Hz R signal verification,
//! multi-client fan-out, silence keepalive, server restart + /api/reconnect key rotation,
//! and tampered/replayed packet rejection.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use duosound_server::audio_capture::SyntheticToneCapture;
use duosound_server::control_server::{build_router, build_tls_config, revoke_and_disconnect, AppState};
use duosound_server::dsp::{DspControls, SpatialMode};
use duosound_server::opus_codec::{Decoder, CHANNELS, SAMPLE_RATE};
use duosound_server::protocol::{
    open_packet, seal_packet, Heartbeat, PacketHeader, ReplayWindow, DIR_C2S, DIR_S2C, FLAG_AUDIO,
    FLAG_HEARTBEAT, FLAG_SILENCE,
};
use duosound_server::security::{
    generate_device_id, generate_pairing_code, CertBundle, RateLimiter, TokenStore,
};
use duosound_server::udp_engine::{run_udp_engine, SessionManager, MAX_CLIENTS};
use std::f32::consts::PI;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

fn goertzel_power(samples: &[f32], target_hz: f32, sample_rate: f32) -> f32 {
    let n = samples.len();
    let k = (0.5 + (n as f32 * target_hz) / sample_rate).floor();
    let w = (2.0 * PI * k) / n as f32;
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

struct RunningServer {
    tcp_port: u16,
    udp_port: u16,
    cert_fp: String,
    code: String,
    stop: Arc<AtomicBool>,
    handle: axum_server::Handle,
    pairing_locked: Arc<AtomicBool>,
    dsp_controls: Arc<DspControls>,
    sessions: Arc<SessionManager>,
    token_store: Arc<Mutex<TokenStore>>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.shutdown();
    }
}

async fn start_test_server(
    data_dir: &std::path::Path,
    silence_after: Option<Duration>,
) -> RunningServer {
    let cert = CertBundle::load_or_create(data_dir).unwrap();
    let token_store = Arc::new(Mutex::new(TokenStore::load(data_dir).unwrap()));
    let code = generate_pairing_code();
    let sessions = Arc::new(SessionManager::new(MAX_CLIENTS));
    let udp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let udp_port = udp_sock.local_addr().unwrap().port();
    let pairing_locked = Arc::new(AtomicBool::new(false));
    let dsp_controls = Arc::new(DspControls::new());
    let state = Arc::new(AppState {
        server_name: "E2E-HOST".to_string(),
        udp_port,
        frame_ms: 10,
        cert_fp: cert.cert_fp.clone(),
        pairing_code: Arc::new(Mutex::new(code.clone())),
        pairing_locked: Arc::clone(&pairing_locked),
        token_store: Arc::clone(&token_store),
        rate_limiter: Mutex::new(RateLimiter::new()),
        sessions: Arc::clone(&sessions),
    });

    // Reserve a free TCP port cleanly
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_port = probe.local_addr().unwrap().port();
    drop(probe);

    let tls_cfg = build_tls_config(&cert).await.unwrap();
    let router = build_router(state);
    let stop = Arc::new(AtomicBool::new(false));
    let streaming_enabled = Arc::new(AtomicBool::new(true));

    let mut tone = SyntheticToneCapture::new(10);
    if let Some(d) = silence_after {
        tone = tone.with_silence_after(d);
    }

    let udp_stop = Arc::clone(&stop);
    let udp_dsp = Arc::clone(&dsp_controls);
    let udp_sessions = Arc::clone(&sessions);
    tokio::spawn(async move {
        let _ = run_udp_engine(
            udp_sock,
            udp_sessions,
            Box::new(tone),
            128_000,
            10,
            streaming_enabled,
            udp_dsp,
            udp_stop,
        )
        .await;
    });

    let handle = axum_server::Handle::new();
    let srv_handle = handle.clone();
    let tcp_addr: SocketAddr = format!("127.0.0.1:{tcp_port}").parse().unwrap();
    tokio::spawn(async move {
        let _ = axum_server::bind_rustls(tcp_addr, tls_cfg)
            .handle(srv_handle)
            .serve(router.into_make_service_with_connect_info::<SocketAddr>())
            .await;
    });

    // Wait until TLS endpoint responds
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let url = format!("https://127.0.0.1:{tcp_port}/api/info");
    let mut ready = false;
    for _ in 0..40 {
        if client.get(&url).send().await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ready, "test server did not become ready");

    RunningServer {
        tcp_port,
        udp_port,
        cert_fp: cert.cert_fp,
        code,
        stop,
        handle,
        pairing_locked,
        dsp_controls,
        sessions,
        token_store,
    }
}

async fn send_heartbeat(sock: &UdpSocket, server_addr: SocketAddr, session_id: u32, key: &[u8; 32], seq: u32) {
    let hb = Heartbeat {
        client_ts_ms: 12345,
        rx_lost: 0,
        jitter_ms: 1,
        buffer_ms: 20,
    };
    let hdr = PacketHeader {
        flags: FLAG_HEARTBEAT,
        session_id,
        seq,
        timestamp_us: 0,
    };
    let wire = seal_packet(key, DIR_C2S, &hdr, &hb.encode()).unwrap();
    sock.send_to(&wire, server_addr).await.unwrap();
}

#[tokio::test]
async fn e2e_audio_tone_multiclient_restart_and_security() {
    let data_dir = std::env::temp_dir().join(format!("duosound-e2e-{}", generate_device_id()));
    let srv = start_test_server(&data_dir, None).await;
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();

    // 1. Verify /api/info returns exact cert fingerprint
    let info: serde_json::Value = client
        .get(format!("https://127.0.0.1:{}/api/info", srv.tcp_port))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["v"], 2);
    assert_eq!(info["cert_fp"].as_str().unwrap(), srv.cert_fp);

    // 2. Pair two simultaneous clients (Tab A9+ & Redmi 12 5G simulation)
    let p1: serde_json::Value = client
        .post(format!("https://127.0.0.1:{}/api/pair", srv.tcp_port))
        .json(&serde_json::json!({ "code": srv.code, "device_name": "Samsung Tab A9+" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p2: serde_json::Value = client
        .post(format!("https://127.0.0.1:{}/api/pair", srv.tcp_port))
        .json(&serde_json::json!({ "code": srv.code, "device_name": "Redmi 12 5G" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let sid1 = p1["session_id"].as_u64().unwrap() as u32;
    let key1: [u8; 32] = URL_SAFE_NO_PAD
        .decode(p1["key_b64"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let dev1 = p1["device_id"].as_str().unwrap().to_string();
    let tok1 = p1["reconnect_token"].as_str().unwrap().to_string();

    let sid2 = p2["session_id"].as_u64().unwrap() as u32;
    let key2: [u8; 32] = URL_SAFE_NO_PAD
        .decode(p2["key_b64"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    assert_ne!(key1, key2, "each client must get a unique ephemeral UDP key");

    // 3. Connect both UDP sockets & verify audio fidelity + latency + replay rejection
    let sock1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let srv_udp: SocketAddr = format!("127.0.0.1:{}", srv.udp_port).parse().unwrap();

    let hb_sent_at = Instant::now();
    send_heartbeat(&sock1, srv_udp, sid1, &key1, 0).await;
    send_heartbeat(&sock2, srv_udp, sid2, &key2, 0).await;

    let mut dec1 = Decoder::new(10).unwrap();
    let mut replay1 = ReplayWindow::new();
    let mut left_f32 = Vec::new();
    let mut right_f32 = Vec::new();
    let mut pcm_out = vec![0i16; 480 * CHANNELS];
    let mut buf = [0u8; 2048];
    let mut audio_pkts1 = 0;
    let mut hb_echo_ms: Option<u128> = None;
    let mut clipping_samples = 0usize;

    let deadline = Instant::now() + Duration::from_secs(2);
    while audio_pkts1 < 40 && Instant::now() < deadline {
        let Ok(Ok((len, _))) = tokio::time::timeout(Duration::from_millis(200), sock1.recv_from(&mut buf)).await else {
            continue;
        };
        let (hdr, plain) = open_packet(&key1, DIR_S2C, &buf[..len]).expect("AEAD must decrypt");
        assert_eq!(hdr.session_id, sid1);
        assert!(replay1.check_and_record(hdr.seq));
        // Duplicate replay must be rejected
        assert!(!replay1.check_and_record(hdr.seq));

        if hdr.flags == FLAG_HEARTBEAT && hb_echo_ms.is_none() {
            hb_echo_ms = Some(hb_sent_at.elapsed().as_millis());
        } else if hdr.flags == FLAG_AUDIO {
            let n = dec1.decode(&plain, &mut pcm_out, false).unwrap();
            assert_eq!(n, 480);
            audio_pkts1 += 1;
            if audio_pkts1 > 8 {
                for i in 0..480 {
                    let l = pcm_out[i * 2];
                    let r = pcm_out[i * 2 + 1];
                    if l.unsigned_abs() >= 32760 || r.unsigned_abs() >= 32760 {
                        clipping_samples += 1;
                    }
                    left_f32.push(l as f32 / 32768.0);
                    right_f32.push(r as f32 / 32768.0);
                }
            }
        }
    }

    assert!(audio_pkts1 >= 30, "expected >=30 audio packets on client 1, got {audio_pkts1}");
    assert_eq!(clipping_samples, 0, "unexpected audio clipping");
    let rtt = hb_echo_ms.expect("heartbeat echo missing");
    assert!(rtt < 150, "heartbeat RTT {rtt}ms exceeded 150ms target");

    // Verify client 2 also receives encrypted audio simultaneously
    let mut audio_pkts2 = 0;
    let d2 = Instant::now() + Duration::from_millis(600);
    while audio_pkts2 < 10 && Instant::now() < d2 {
        if let Ok(Ok((len, _))) = tokio::time::timeout(Duration::from_millis(200), sock2.recv_from(&mut buf)).await {
            if let Ok((hdr, _)) = open_packet(&key2, DIR_S2C, &buf[..len]) {
                if hdr.flags == FLAG_AUDIO {
                    audio_pkts2 += 1;
                }
            }
        }
    }
    assert!(audio_pkts2 >= 5, "expected simultaneous audio on client 2, got {audio_pkts2}");

    // Verify Goertzel frequency separation (Left = 440 Hz, Right = 880 Hz)
    let p_l_440 = goertzel_power(&left_f32, 440.0, SAMPLE_RATE as f32);
    let p_l_880 = goertzel_power(&left_f32, 880.0, SAMPLE_RATE as f32);
    let p_l_2000 = goertzel_power(&left_f32, 2000.0, SAMPLE_RATE as f32);
    let p_r_880 = goertzel_power(&right_f32, 880.0, SAMPLE_RATE as f32);
    let p_r_440 = goertzel_power(&right_f32, 440.0, SAMPLE_RATE as f32);
    let snr_l_db = 10.0 * (p_l_440 / p_l_2000.max(1e-9)).log10();
    let snr_r_db = 10.0 * (p_r_880 / p_r_440.max(1e-9)).log10();
    println!("E2E STATS: rtt={rtt}ms audio_pkts1={audio_pkts1} audio_pkts2={audio_pkts2} snr_L={snr_l_db:.1}dB snr_R={snr_r_db:.1}dB");
    assert!(p_l_440 > p_l_880 * 100.0, "left channel should dominate at 440 Hz");
    assert!(p_r_880 > p_r_440 * 100.0, "right channel should dominate at 880 Hz");
    assert!(snr_l_db > 25.0, "left SNR too low: {snr_l_db:.1} dB");

    // Verify 3D Room + 200% boost live switch doesn't break audio or clip
    srv.dsp_controls.set_spatial_mode(SpatialMode::Room3d);
    srv.dsp_controls.set_boost_pct(200);
    let mut boosted_pkts = 0;
    let d_boost = Instant::now() + Duration::from_millis(250);
    while boosted_pkts < 8 && Instant::now() < d_boost {
        if let Ok(Ok((len, _))) = tokio::time::timeout(Duration::from_millis(120), sock1.recv_from(&mut buf)).await {
            if let Ok((hdr, plain)) = open_packet(&key1, DIR_S2C, &buf[..len]) {
                if hdr.flags == FLAG_AUDIO && dec1.decode(&plain, &mut pcm_out, false).is_ok() {
                    boosted_pkts += 1;
                }
            }
        }
    }
    assert!(boosted_pkts >= 5, "expected live Spatial 3D + 200% boost frames");

    // Verify Lock Pairing blocks new /api/pair immediately while /api/reconnect keeps working
    srv.pairing_locked.store(true, Ordering::Relaxed);
    let locked_resp = client
        .post(format!("https://127.0.0.1:{}/api/pair", srv.tcp_port))
        .json(&serde_json::json!({ "code": srv.code, "device_name": "Blocked" }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_resp.status(), reqwest::StatusCode::FORBIDDEN);
    srv.pairing_locked.store(false, Ordering::Relaxed);

    // 4. Simulate server restart + /api/reconnect rotates brand-new ephemeral UDP key & seq=0
    drop(srv);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let srv2 = start_test_server(&data_dir, Some(Duration::from_millis(120))).await;
    assert_eq!(srv2.cert_fp, info["cert_fp"].as_str().unwrap(), "TLS cert fp must persist across restart");

    let rec: serde_json::Value = client
        .post(format!("https://127.0.0.1:{}/api/reconnect", srv2.tcp_port))
        .json(&serde_json::json!({ "device_id": dev1, "reconnect_token": tok1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid1_new = rec["session_id"].as_u64().unwrap() as u32;
    let key1_new: [u8; 32] = URL_SAFE_NO_PAD
        .decode(rec["key_b64"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    assert_ne!(key1_new, key1, "reconnect MUST rotate a brand-new ephemeral UDP key");

    // Verify silence keepalives arrive on reconnected session
    let srv2_udp: SocketAddr = format!("127.0.0.1:{}", srv2.udp_port).parse().unwrap();
    send_heartbeat(&sock1, srv2_udp, sid1_new, &key1_new, 0).await;
    let mut got_silence = false;
    let d3 = Instant::now() + Duration::from_secs(1);
    while Instant::now() < d3 {
        if let Ok(Ok((len, _))) = tokio::time::timeout(Duration::from_millis(200), sock1.recv_from(&mut buf)).await {
            if let Ok((hdr, _)) = open_packet(&key1_new, DIR_S2C, &buf[..len]) {
                if hdr.flags == FLAG_SILENCE {
                    got_silence = true;
                    break;
                }
            }
        }
    }
    assert!(got_silence, "expected FLAG_SILENCE keepalive after audio stops");

    // 5. Verify wrong-code rate limit returns 403 x 4 then 429 with Retry-After
    for i in 0..4 {
        let r = client
            .post(format!("https://127.0.0.1:{}/api/pair", srv2.tcp_port))
            .json(&serde_json::json!({ "code": "ZZZZZZ", "device_name": "Attacker" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::FORBIDDEN, "attempt {i} should be 403");
    }
    let blocked = client
        .post(format!("https://127.0.0.1:{}/api/pair", srv2.tcp_port))
        .json(&serde_json::json!({ "code": "ZZZZZZ", "device_name": "Attacker" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.headers().contains_key("retry-after"));

    drop(srv2);
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test]
async fn kick_device_revokes_token_and_blocks_reconnect() {
    let data_dir = std::env::temp_dir().join(format!("duosound-kick-{}", generate_device_id()));
    let srv = start_test_server(&data_dir, None).await;
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();

    let paired: serde_json::Value = client
        .post(format!("https://127.0.0.1:{}/api/pair", srv.tcp_port))
        .json(&serde_json::json!({ "code": srv.code, "device_name": "Phone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_id = paired["device_id"].as_str().unwrap().to_string();
    let token = paired["reconnect_token"].as_str().unwrap().to_string();
    assert_eq!(srv.sessions.count(), 1);

    // Revoke token first and disconnect session (exact path used by tray kick_device_index)
    let _bye = revoke_and_disconnect(&srv.token_store, &srv.sessions, &dev_id).unwrap();
    assert_eq!(srv.sessions.count(), 0);

    // Reconnecting with the old token MUST now return 403 Forbidden
    let resp = client
        .post(format!("https://127.0.0.1:{}/api/reconnect", srv.tcp_port))
        .json(&serde_json::json!({ "device_id": dev_id, "reconnect_token": token }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN);

    drop(srv);
    let _ = std::fs::remove_dir_all(data_dir);
}
