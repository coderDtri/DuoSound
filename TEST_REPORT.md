# DuoSound v2 Test & Verification Report

**Date:** 2026-12-25  
**Host OS:** Windows 11 (`Microsoft Windows NT 10.0.26300.0`)  
**Toolchains Installed & Verified:**
- Rust `1.100.1` (`x86_64-pc-windows-msvc`)
- Eclipse Temurin JDK `17.0.21.1+2`
- Android SDK `platforms/android-36`, `build-tools/36.0.0`, `platform-tools` (`adb 37.0.3`), `ndk/28.2.13676358` (r28c), `cmake/3.31.6`
- Gradle `8.11.1`
- Official `opus-1.5.2.tar.gz` (SHA-256 verified: `65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1`)

---

## Packaged Deliverables

| Artifact | Size | SHA-256 |
|---|---|---|
| `dist/DuoSound.exe` | 6,712,320 bytes (6.4 MB) | `A2838FEBF27D17F90943DF152C28AF715AEEED55C58ED2CF87D8651A0BBFCFBE` |
| `dist/DuoSound.apk` (signed, R8) | 4,316,269 bytes (4.1 MB) | `26A24632115D0E6FF55E7915C31C0FF690A03E761F955BBBBEB84AF7FDFCFA47` |

*(Release keystore generated locally with a CSPRNG password at `%USERPROFILE%\.duosound-signing\duosound-release.jks` — strictly outside git and never committed.)*

---

## Automated Checks Run (Exact Results)

| Layer | Command | Result |
|---|---|---|
| **Server lint** | `cargo clippy --manifest-path server/Cargo.toml --all-targets -- -D warnings` | **PASS** — 0 warnings, 0 errors |
| **Server unit tests** | `cargo test --manifest-path server/Cargo.toml --lib` | **PASS** — **15 / 15 passed** in `0.15s` |
| **Server E2E audio/crypto/restart** | `cargo test --manifest-path server/Cargo.toml --test e2e_integration -- --nocapture --test-threads=1` | **PASS** — `1.71s`: `rtt=1ms`, `audio_pkts1=40`, `audio_pkts2=10`, **`snr_L=71.7dB`**, **`snr_R=50.8dB`**, 0 clipped samples |
| **Server release build** | `cargo build --manifest-path server/Cargo.toml --release` | **PASS** — `1m 51s`, static `libopus 1.5.2` linked |
| **Server CLI smoke check** | `dist\DuoSound.exe --help` | **PASS** — exit 0 |
| **Android JVM unit tests** | `gradlew.bat testDebugUnitTest` | **PASS** — 6 / 6 tests passed (AEAD round-trip/tamper, replay window, heartbeat, QR URI validation, jitter buffer reorder/FEC/sync delay, timeout error mapping) |
| **Android lint** | `gradlew.bat lintDebug` | **PASS** — report written to `android/app/build/reports/lint-results-debug.html` |
| **Android debug + signed release** | `gradlew.bat assembleDebug assembleRelease` | **PASS** — R8 minified + shrunk, NDK r28c built `libduosound_opus.so` for `arm64-v8a`, `armeabi-v7a`, `x86_64` |
| **APK signature** | `apksigner.bat verify --verbose dist\DuoSound.apk` | **PASS** — v2 = `true`, v3 = `true`, 1 signer |
| **16 KB ELF page-size alignment** | `zipalign.exe -c -P 16 -v 4 dist\DuoSound.apk` | **PASS** — `arm64-v8a`, `armeabi-v7a`, `x86_64` all `(OK)` |

### Verified inside E2E test suite
- TLS `/api/info` returns exact SHA-256 certificate fingerprint.
- Two simultaneous clients (`Samsung Tab A9+` & `Redmi 12 5G` simulation) receive independent ephemeral UDP keys and simultaneous encrypted audio.
- Real `libopus 1.5.2` 10 ms encode → ChaCha20-Poly1305 AEAD UDP → decrypt → decode preserves 440 Hz Left (`71.7 dB` SNR) and 880 Hz Right (`50.8 dB` SNR) with 0 clipping.
- Replay protection rejects duplicate sequence numbers.
- Server restart preserves TLS certificate fingerprint; `POST /api/reconnect` rotates a **brand-new ephemeral UDP key** and resets `seq = 0`.
- Prolonged silence emits `FLAG_SILENCE` keepalive frames.
- Wrong pairing codes return `403` × 4 then **`429 Too Many Requests`** with `Retry-After` header.

---

## Multi-Agent & Independent Reviews (Honest Status)

| Agent / Tool | Status | Notes |
|---|---|---|
| **Architect (Gemini)** | Completed | Spec, plan, wire protocol, integration, builds, packaging |
| **Design Builder Reviewer (Gemini)** | Completed | Caught 5 plan gaps before coding (NDK/libopus requirement, restart key rotation, hotspot topology, browser deferral, speaker-lead physics) |
| **Security Auditor (Gemini, read-only)** | Completed | Found 3 High + 7 Medium + 8 Low items — **all High & Medium items fixed** (see below) |
| **Code Reviewer (Gemini, read-only)** | Completed | Found 6 High + 11 Medium + 15 Low items — **all High & key Medium items fixed** (see below) |
| **OpenCode CLI (`v2.5.1`)** | **Canceled / did not finish** | Hung twice after `cli starting args=["serve","--stdio","--port","0"]` with `opencode/deepseek-v4.1-flash-free`; canceled per user directive |
| **Local Ollama (`qwen2.5-coder:latest`)** | **Failed to start** | Crashed with `CUDA error: shared object initialization failed` (`0xc0000409`); replaced by Gemini independent read-only Code Reviewer + Security Auditor |

### High & Medium Review Findings Fixed
1. **Elevated firewall command injection (H1):** Removed `cmd.exe` shell completely; resolves `%SystemRoot%\System32\netsh.exe` directly via `ShellExecuteW` with `CREATE_NO_WINDOW` on reads and restricts UDP beacon rule to `program=<exe>`.
2. **Manual TOFU fingerprint verification (H2):** Android `fetchInfo` now strictly trusts the observed TLS peer certificate SHA-256 (rejects JSON mismatch); Windows tray window displays the short fingerprint (`XXXXXX-XXXXXX`).
3. **Deep-link hijacking (H3):** External `duosound://pair` intents now require explicit user confirmation dialog before overwriting pairing state.
4. **Rate limiting & TOCTOU (M1, M3):** Added rate limiting to `/api/unpair`; held `rate_limiter` lock across check → verify → record; canonicalized IPv4-mapped IPv6 and added pruning.
5. **Input bounds & JNI safety (M5, M6, M7):** Overflow-safe `opus_jni.cpp` bounds check + `std::nothrow`; capped Android HTTP responses at 16 KB; strict host/code/43-char-fp validation; `#[serde(deny_unknown_fields)]` on server requests; rollback on `503 server_full`.
6. **Memory safety & audio correctness:** Added bounds checks to safe `Decoder::decode`/`decode_plc`; fixed `u64` 8-byte alignment for `GetAdaptersAddresses`; fixed WASAPI prolonged-silence keepalives + COM drop order; cached `ChaCha20Poly1305` ciphers and moved AEAD decryption outside the global session mutex; moved firewall/IP polling off tray `WM_PAINT`; validated `--frame-ms`; shared single `pairing_code` `Arc`; redacted tokens/keys in Kotlin `toString()`.

---

## Explicitly NOT Tested Yet (Requires Real Hardware / Follow-Up)

1. **Real Windows 11 laptop + Samsung Galaxy Tab A9+ + Redmi 12 5G over your phone hotspot** (manual test — waiting for you!).
2. **Physical Wi-Fi latency & hotspot client-isolation check** (automated E2E measured loopback `1 ms`, not real radio Wi-Fi RTT).
3. **Screen-off playback on Samsung One UI / Xiaomi HyperOS** (requires setting battery to *Unrestricted / No restrictions* on real devices).
4. **Real headphone plug/unplug WASAPI hot-swap** (implemented via `IMMNotificationClient`; not yet triggered on physical hardware).
5. **1-hour continuous soak test** for long-term clock drift and memory growth (not run inside this build turn).
6. **Windows Firewall UAC elevation click** (`Fix Firewall` button tested by unit test for generated args only; requires manual click with UAC prompt).
7. **Known minor items deferred for v2.1:** Windows `INetFwPolicy2` COM API (locale-independent firewall check), Android `EncryptedSharedPreferences` / Keystore wrapping for `reconnect_token` (currently private app storage with `allowBackup="false"`), Linux PipeWire backend, optional browser fallback player, and NSIS `.msi`/installer wrapper.

---

## DuoSound v3 Update (Built Alongside Live v2)

**User live confirmation of v2:** Screenshot showed `Wi-Fi IP: <lan-ip>:65530 | Streaming | Devices: 2 | Firewall: OK (Private + Public)`. User reported packet loss and delay drift across devices on the phone hotspot, and requested Spatial 3D, Audio Boost X200, `unslop` UI, `Solo`/`All` output selection, higher security, lower resource use, and an updated APK. Both v2 artifacts were left untouched.

### Packaged v3 Deliverables

| Artifact | Size | SHA-256 |
|---|---|---|
| `dist/DuoSound-v3.exe` | 6,810,112 bytes (6.5 MB) | `D9A6FAFF833E85B8831D507DD0C54F3FBBD2B46A1FF22FECB39B5D37B87349D8` |
| `dist/DuoSound-v3.apk` (signed, R8, `versionCode 3`) | 4,316,269 bytes (4.1 MB) | `328885EDB45F50949DB5CF1A846642C695068380C4675459D872CB52A47F5F58` |

### v3 Automated Checks

| Layer | Result |
|---|---|
| `cargo test --lib` | **PASS** — **19 / 19 passed** (`0.16s`, includes 4 new DSP tests) |
| `cargo test --test e2e_integration` | **PASS** — `1.94s`, `rtt=7ms`, `snr_L=65.3dB`, `snr_R=50.5dB`, live `Room3d + 200% boost`, `Lock pairing` |
| `cargo clippy --all-targets -- -D warnings` | **PASS** — 0 warnings, 0 errors |
| `cargo build --release` | **PASS** — `1m 38s` |
| `gradlew.bat testDebugUnitTest lintDebug assembleRelease` | **PASS** — **7 / 7 JVM unit tests** (including `jitterBufferAutoSyncTrimsDriftBacklog`) |
| `apksigner verify dist\DuoSound-v3.apk` | **PASS** — v2 = `true`, v3 = `true`, 1 signer |
| `zipalign -c -P 16 dist\DuoSound-v3.apk` | **PASS** — `arm64-v8a`, `armeabi-v7a`, `x86_64` all `(OK)` |
| **v3 Security & Code Reviewer (read-only)** | Found 1 critical (`WM_CREATE` import), 8 Medium, 11 Low — **all High & Medium findings fixed** |

### v3 Features Added
- **Zero-alloc Spatial 3D (`Off` / `Wide` / `3D room`) + Audio Boost `100%–200%`** with soft-knee `tanh` limiter & subnormal flush (`server/src/dsp.rs`).
- **Hotspot anti-loss & auto-sync:** `20 ms` default frame size (halves Wi-Fi packet rate), `15%→25%` adaptive Opus in-band FEC + bitrate recovery, `256 KB` UDP send buffer, `THREAD_PRIORITY_HIGHEST` capture, tight 20 ms WASAPI buffer + stale-frame ceiling, **`Re-sync`** button, and **`JitterBuffer` auto-sync drift ceiling** in v3 APK.
- **`Solo` / `All` output selector:** Route live audio to **any single** connected device (others receive silence keepalives) or back to **all** devices together.
- **`unslop`-crafted dark studio UI** on both Windows (`#141416` / `#1C1C1F` / `#2DD4BF` teal, double-buffered GDI, Segoe UI + Consolas, live L/R meters, `Hide` masks both code and QR, `Lock` pairing, per-row `Disconnect`, real RAM readout) and Android (`MainActivity.kt`).
- **Security hardening:** Router-wide `Cache-Control: no-store` + `X-Content-Type-Options: nosniff` middleware, DER fingerprint recomputation with strict PEM boundary check, atomic writes via temp file + rename, corrupt `paired-devices.json` fail-closed backup, `SessionIdCollision` retry on `/api/reconnect`, `Hide` masks QR, `SetCapture`/`ReleaseCapture`, font restore before `DeleteObject`, background firewall fix.

### Still Needs Real-Device Confirmation (v3)
- Close v2 `DuoSound.exe`, launch **`dist/DuoSound-v3.exe`**, install **`dist/DuoSound-v3.apk`** on Samsung Tab A9+ & Redmi 12 5G, and confirm: packet loss drop with `20 ms` + adaptive FEC, auto-sync stability over extended playback, `3D room` + `200%` boost sound quality, and `Solo` / `All` switching.
- Real note on `IP_TOS`: Windows 11 ignores user `IP_TOS` unless `DisableUserTOSSetting=0` is enabled; true hardware WMM tagging would require qWAVE in a future release.

