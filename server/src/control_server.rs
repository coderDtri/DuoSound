//! TLS 1.3 HTTPS control plane on TCP :65530.
//! Endpoints: GET /api/info, POST /api/pair, POST /api/reconnect, POST /api/unpair.
//! Enforces 8 KB max body, constant-time code/token checks, and per-IP rate limiting.

use crate::opus_codec::{CHANNELS, SAMPLE_RATE};
use crate::security::{
    constant_time_eq, generate_session_id, generate_session_key, CertBundle, RateLimiter,
    TokenStore,
};
use crate::udp_engine::SessionManager;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum_server::tls_rustls::RustlsConfig;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tracing::info;

pub const MAX_BODY_BYTES: usize = 8192;

pub struct AppState {
    pub server_name: String,
    pub udp_port: u16,
    pub frame_ms: u16,
    pub cert_fp: String,
    pub pairing_code: Arc<Mutex<String>>,
    pub pairing_locked: Arc<std::sync::atomic::AtomicBool>,
    pub token_store: Arc<Mutex<TokenStore>>,
    pub rate_limiter: Mutex<RateLimiter>,
    pub sessions: Arc<SessionManager>,
}

#[derive(Serialize)]
struct InfoResponse {
    v: u8,
    name: String,
    udp_port: u16,
    cert_fp: String,
    clients: usize,
    max_clients: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairRequest {
    code: String,
    #[serde(default)]
    device_name: String,
    #[allow(dead_code)]
    #[serde(default)]
    udp_listen_port: u16,
}

#[derive(Serialize)]
struct PairResponse {
    device_id: String,
    reconnect_token: String,
    session_id: u32,
    key_b64: String,
    udp_port: u16,
    sample_rate: u32,
    channels: usize,
    frame_ms: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconnectRequest {
    device_id: String,
    reconnect_token: String,
    #[allow(dead_code)]
    #[serde(default)]
    udp_listen_port: u16,
}

#[derive(Serialize)]
struct ReconnectResponse {
    session_id: u32,
    key_b64: String,
    udp_port: u16,
    sample_rate: u32,
    channels: usize,
    frame_ms: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnpairRequest {
    device_id: String,
    reconnect_token: String,
    #[serde(default)]
    revoke: bool,
}

fn add_security_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

async fn security_headers_mw(resp: Response) -> Response {
    add_security_headers(resp)
}

fn rate_limited_response(retry_after: u64) -> Response {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({ "error": "rate_limited", "retry_after": retry_after })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    add_security_headers(resp)
}

async fn get_info(State(state): State<Arc<AppState>>) -> Response {
    add_security_headers(
        Json(InfoResponse {
            v: 2,
            name: state.server_name.clone(),
            udp_port: state.udp_port,
            cert_fp: state.cert_fp.clone(),
            clients: state.sessions.count(),
            max_clients: state.sessions.max_clients(),
        })
        .into_response(),
    )
}

async fn post_pair(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<PairRequest>,
) -> Response {
    if state.pairing_locked.load(std::sync::atomic::Ordering::Relaxed) {
        return add_security_headers(
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "pairing_locked" })),
            )
                .into_response(),
        );
    }
    let ip = peer.ip();
    let given = req.code.trim().to_ascii_uppercase();
    let expected = state.pairing_code.lock().unwrap().clone();
    {
        let mut rl = state.rate_limiter.lock().unwrap();
        if let Err(wait) = rl.check(ip) {
            return rate_limited_response(wait);
        }
        if given.len() != 6 || !given.bytes().all(|b| b.is_ascii_alphanumeric()) {
            if let Some(wait) = rl.record_failure(ip) {
                return rate_limited_response(wait);
            }
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "bad_code" }))).into_response();
        }
        if !constant_time_eq(given.as_bytes(), expected.as_bytes()) {
            if let Some(wait) = rl.record_failure(ip) {
                return rate_limited_response(wait);
            }
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "wrong_code" }))).into_response();
        }
        rl.record_success(ip);
    }

    if state.sessions.count() >= state.sessions.max_clients() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "server_full" })))
            .into_response();
    }

    let (device_id, reconnect_token) = match state.token_store.lock().unwrap().add_device(&req.device_name) {
        Ok(pair) => pair,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "store_failed" })))
                .into_response();
        }
    };

    let clean_name: String = req.device_name.chars().filter(|c| !c.is_control()).take(48).collect();
    let mut registered_sid = None;
    for _ in 0..4 {
        let candidate_sid = generate_session_id();
        let key = generate_session_key();
        match state
            .sessions
            .register_session(candidate_sid, device_id.clone(), clean_name.clone(), key)
        {
            Ok(()) => {
                registered_sid = Some((candidate_sid, key));
                break;
            }
            Err(crate::udp_engine::RegisterSessionError::SessionIdCollision) => continue,
            Err(crate::udp_engine::RegisterSessionError::CapacityReached) => break,
        }
    }
    let Some((session_id, key)) = registered_sid else {
        let _ = state.token_store.lock().unwrap().revoke(&device_id);
        return add_security_headers(
            (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "server_full" })))
                .into_response(),
        );
    };

    info!("Paired device '{}' from {}", clean_name, ip);
    add_security_headers(
        (
            StatusCode::OK,
            Json(PairResponse {
                device_id,
                reconnect_token,
                session_id,
                key_b64: URL_SAFE_NO_PAD.encode(key),
                udp_port: state.udp_port,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                frame_ms: state.frame_ms,
            }),
        )
            .into_response(),
    )
}

async fn post_reconnect(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<ReconnectRequest>,
) -> Response {
    let ip = peer.ip();
    let rec = {
        let mut rl = state.rate_limiter.lock().unwrap();
        if let Err(wait) = rl.check(ip) {
            return rate_limited_response(wait);
        }
        let found = state
            .token_store
            .lock()
            .unwrap()
            .verify_device(&req.device_id, &req.reconnect_token);
        let Some(rec) = found else {
            if let Some(wait) = rl.record_failure(ip) {
                return rate_limited_response(wait);
            }
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "invalid_token" }))).into_response();
        };
        rl.record_success(ip);
        rec
    };

    // Rotate brand-new ephemeral UDP key & session_id starting at seq = 0 (zero nonce reuse).
    let mut registered = None;
    for _ in 0..4 {
        let candidate_sid = generate_session_id();
        let key = generate_session_key();
        match state
            .sessions
            .register_session(candidate_sid, rec.device_id.clone(), rec.name.clone(), key)
        {
            Ok(()) => {
                registered = Some((candidate_sid, key));
                break;
            }
            Err(crate::udp_engine::RegisterSessionError::SessionIdCollision) => continue,
            Err(crate::udp_engine::RegisterSessionError::CapacityReached) => break,
        }
    }
    let Some((session_id, key)) = registered else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "server_full" })))
            .into_response();
    };

    info!("Reconnected device '{}' with rotated UDP key", rec.name);
    (
        StatusCode::OK,
        Json(ReconnectResponse {
            session_id,
            key_b64: URL_SAFE_NO_PAD.encode(key),
            udp_port: state.udp_port,
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
            frame_ms: state.frame_ms,
        }),
    )
        .into_response()
}

async fn post_unpair(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UnpairRequest>,
) -> Response {
    let ip = peer.ip();
    {
        let mut rl = state.rate_limiter.lock().unwrap();
        if let Err(wait) = rl.check(ip) {
            return rate_limited_response(wait);
        }
        let valid = state
            .token_store
            .lock()
            .unwrap()
            .verify_device(&req.device_id, &req.reconnect_token)
            .is_some();
        if !valid {
            if let Some(wait) = rl.record_failure(ip) {
                return rate_limited_response(wait);
            }
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "invalid_token" }))).into_response();
        }
        rl.record_success(ip);
    }
    state.sessions.remove_device(&req.device_id);
    if req.revoke {
        let _ = state.token_store.lock().unwrap().revoke(&req.device_id);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

/// Revokes a device's persisted reconnect token first, then clears solo routing (if active)
/// and removes its active UDP session, returning encrypted disconnect datagrams to send.
/// If revoking or saving the token store fails, the session is left untouched.
pub fn revoke_and_disconnect(
    token_store: &Mutex<TokenStore>,
    sessions: &SessionManager,
    device_id: &str,
) -> anyhow::Result<Vec<(SocketAddr, Vec<u8>)>> {
    {
        let mut store = token_store
            .lock()
            .map_err(|_| anyhow::anyhow!("token store lock poisoned"))?;
        store.revoke(device_id)?;
    }
    if sessions.solo_device().as_deref() == Some(device_id) {
        sessions.set_solo_device(None);
    }
    Ok(sessions.remove_device_with_disconnect(device_id))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/info", get(get_info))
        .route("/api/pair", post(post_pair))
        .route("/api/reconnect", post(post_reconnect))
        .route("/api/unpair", post(post_unpair))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::map_response(security_headers_mw))
        .with_state(state)
}

pub async fn build_tls_config(cert: &CertBundle) -> anyhow::Result<RustlsConfig> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = RustlsConfig::from_pem(
        cert.cert_pem.clone().into_bytes(),
        cert.key_pem.clone().into_bytes(),
    )
    .await?;
    Ok(cfg)
}
