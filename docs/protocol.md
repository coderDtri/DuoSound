# DuoSound Wire Protocol Specification

**Version:** `2` (used by DuoSound v2 and v3)
**Status:** Source of truth for both `server/` (Rust) and `android/` (Kotlin + JNI)

## Ports

| Port | Protocol | Purpose |
|---|---|---|
| `65530` | TCP / TLS 1.2–1.3 | Control plane: info, pairing, reconnect/key-rotation, unpair (TLS 1.3 preferred on Android 10+; TLS 1.2 allowed for `minSdk 24` compatibility) |
| `65531` | UDP | Data plane: ChaCha20-Poly1305 encrypted Opus audio & heartbeats |
| `65532` | UDP broadcast | Discovery beacon fallback (when mDNS multicast is dropped by hotspot) |

## mDNS Discovery

- Service type: `_duosound._tcp.local.`
- Port: `65530`
- TXT records: `v=2`, `udp=65531`, `name=<hostname>`

## UDP Discovery Beacon (`:65532`, every 2 s)

UTF-8 JSON payload (max 512 bytes, non-secret metadata only):
```json
{ "v": 2, "name": "LAPTOP", "host": "192.0.2.10", "port": 65530, "udp_port": 65531, "cert_fp": "<base64url-sha256>" }
```

## QR Pairing URI

```
duosound://pair?v=2&host=<ipv4>&port=65530&udp=65531&code=<6-char>&fp=<base64url-sha256>
```

- `code` uses the 32-character unambiguous uppercase alphabet excluding `0, 1, I, O`: `ABCDEFGHJKLMNPQRSTUVWXYZ23456789` (30 bits of entropy).
- `fp` is standard unpadded base64url SHA-256 of the server's DER X.509 certificate.

## Control Plane (HTTPS / TLS 1.3 on TCP `:65530`)

Max request body: **8192 bytes**. Strict JSON parsing. Reject invalid Content-Type or oversized payloads with `400`/`413`.

### `GET /api/info` (unauthenticated)
Response `200 OK`:
```json
{ "v": 2, "name": "LAPTOP", "udp_port": 65531, "cert_fp": "<base64url-sha256>", "clients": 1, "max_clients": 16 }
```

### `POST /api/pair` (rate-limited: 5 failures / 60 s per IP → progressive lockout 30s / 120s / 600s, HTTP `429` + `Retry-After`)
Request:
```json
{ "code": "AB12CD", "device_name": "Galaxy Tab A9+", "udp_listen_port": 0 }
```
Response `200 OK`:
```json
{
  "device_id": "<16-hex-id>",
  "reconnect_token": "<base64url-32-bytes>",
  "session_id": 123456789,
  "key_b64": "<base64url-32-bytes-ephemeral-chacha20-key>",
  "udp_port": 65531,
  "sample_rate": 48000,
  "channels": 2,
  "frame_ms": 10
}
```
Errors: `400` bad input, `403` wrong code, `429` rate limited, `503` max clients reached.

### `POST /api/reconnect` (same rate limit per IP)
Request:
```json
{ "device_id": "<16-hex-id>", "reconnect_token": "<base64url-32-bytes>", "udp_listen_port": 0 }
```
Response `200 OK`: Same shape as `/api/pair` **except** `reconnect_token` is omitted (kept unchanged); returns a **brand-new ephemeral `session_id` and `key_b64` with `seq` starting at `0`**.  
Errors: `400` bad input, `403` unknown/revoked device or bad token, `429` rate limited, `503` max clients reached.

### `POST /api/unpair`
Request:
```json
{ "device_id": "<16-hex-id>", "reconnect_token": "<base64url-32-bytes>", "revoke": false }
```
Response `200 OK`: `{ "ok": true }`.

## Encrypted UDP Data Plane (UDP `:65531`)

### Packet Format
| Bytes | Field | Description |
|---|---|---|
| `0..2` | `magic` | ASCII `"DS"` (`0x44, 0x53`) |
| `2` | `version` | `0x02` |
| `3` | `flags` | `0x01` audio, `0x02` silence/keepalive, `0x03` heartbeat, `0x04` disconnect |
| `4..8` | `session_id` | Big-endian `u32` |
| `8..12` | `seq` | Big-endian `u32`, monotonic starting at `0` per session & direction |
| `12..16` | `timestamp_us` | Big-endian `u32`, monotonic sender timestamp modulo 2^32 microseconds |
| `16..end-16` | `ciphertext` | ChaCha20-Poly1305 encrypted payload |
| `end-16..end` | `tag` | 16-byte Poly1305 authentication tag |

- **AAD:** Bytes `0..16` (exact 16-byte header).
- **Nonce (12 bytes):** `[direction (0x01 S->C, 0x02 C->S), 0x00, 0x00, 0x00, seq_u64_be (8 bytes)]`.
- **Anti-replay:** 64-bit sliding window per session & direction. Reject duplicates and packets older than `head - 63`.
- **Key rotation safety:** `key_b64` is never persisted to disk; every restart or reconnect creates a fresh key & `session_id` starting at `seq = 0`.
- **Session cap:** At `seq == u32::MAX - 1000`, server signals reconnect (`0x04` disconnect) so `seq` never wraps under the same key.

### Payloads
- `0x01` (Audio, S→C): Raw single Opus frame (48 kHz, stereo, 10 ms or 20 ms).
- `0x02` (Silence/Keepalive, S→C): Empty payload (`0` bytes) or 1-byte Opus DTX marker; sent every 100 ms during silence.
- `0x03` (Heartbeat, C→S every 1 s, echoed S→C): 16 bytes big-endian: `client_ts_ms (u64)`, `rx_lost (u32)`, `jitter_ms (u16)`, `buffer_ms (u16)`. Server learns/updates client UDP source address from the first authenticated C→S heartbeat packet. Server expires client after **5 s** without heartbeat.
- `0x04` (Disconnect, either direction): Empty payload.
