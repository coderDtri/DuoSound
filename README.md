<div align="center">

<img src="assets/banner-hero.png" alt="DuoSound v3.2 — Stream Windows 11 audio to every Android device" width="100%" />

<p>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-FA243C?style=flat-square" alt="License" /></a>
  <img src="https://img.shields.io/badge/server-Windows%2011%20%7C%20Rust-0A0A0C?style=flat-square&logo=rust&logoColor=white" alt="Windows Rust Server" />
  <img src="https://img.shields.io/badge/client-Android%207%2B%20%7C%20Kotlin%20%2B%20NDK-0A0A0C?style=flat-square&logo=android&logoColor=30D158" alt="Android Client" />
  <img src="https://img.shields.io/badge/codec-Opus%201.5.2%20%7C%2048%20kHz-0A0A0C?style=flat-square" alt="Opus 1.5.2" />
  <img src="https://img.shields.io/badge/crypto-TLS%201.3%20%2B%20ChaCha20-0A0A0C?style=flat-square" alt="Encryption" />
</p>

**Play your Windows 11 laptop audio through its own speakers AND stream it live to multiple Android phones/tablets over Wi-Fi or a mobile hotspot — no virtual audio drivers required.**

[Quick Start](#quick-start) · [Watch Overview](#video-overview) · [Features](#features) · [Architecture](#architecture) · [Build](#build-from-source)

</div>

---

<p align="center">
  <img src="assets/demo-hero.gif" alt="DuoSound live streaming pipeline preview" width="100%" />
</p>

---

## Video Overview

<p align="center">
  <a href="https://github.com/coderDtri/DuoSound/releases/download/v3.2.1/duosound-overview.mp4">
    <img src="assets/overview-preview.gif" alt="DuoSound 18-second overview preview (click for 720p MP4 with stereo audio)" width="100%" />
  </a>
</p>

<p align="center">
  <sub>Animated preview of the full 18s overview · <a href="https://github.com/coderDtri/DuoSound/releases/download/v3.2.1/duosound-overview.mp4"><b>Download / Watch 720p30 MP4 with stereo audio</b></a></sub>
</p>

---

## Quick Start

<p align="center">
  <img src="assets/how-it-works.gif" alt="3-step setup flow" width="100%" />
</p>

### 1. Windows 11 (Server)
1. Put your laptop and Android devices on the **same Wi-Fi or phone hotspot**.
2. Download and run **`DuoSound-v3.2.1.exe`** from [Releases](https://github.com/coderDtri/DuoSound/releases/latest) (or [build from source](#build-from-source)).
3. Open the **DuoSound** icon in the system tray → **Show Pairing QR**.
4. If the banner shows **Allow Firewall**, click it once to add rules for TCP `65530`, UDP `65531`, and UDP `65532` (Private + Public profiles).

### 2. Android (Client)
1. Install **`DuoSound-v3.2.1.apk`** (Android 7.0+ / API 24–36, 16 KB page-size aligned).
2. Tap **Scan QR Code on Laptop** (or pick your PC from *Nearby Laptops*, or enter the IP + 6-char code manually).
3. Tap **Allow screen-off playback (battery tip)** and set DuoSound to **Unrestricted** / **No restrictions** so audio keeps playing when the screen locks.
4. Use the **0–500 ms Sync Delay** slider on each device to align wireless speakers together (laptop speakers always play live at `t = 0`).

---

## Features

| Area | What you get |
|---|---|
| **Zero virtual drivers** | Captures Windows output via WASAPI loopback with automatic `IMMNotificationClient` device hot-swap |
| **Low-latency audio** | Official **libopus 1.5.2** (48 kHz stereo, 20 ms default / 10 ms optional), selectable **96 / 160 / 256 kbps**, adaptive in-band FEC (`12% → 25%`) for hotspot anti-loss |
| **Real-time DSP** | **Spatial 3D** (`Off` / `Wide` / `3D room`), **Studio EQ** (`Flat` / `Bass+` / `Vocal` / `Hi-Fi`), **Audio Boost** (`100%–200%`, +8 dB transparent peak limiter) |
| **Multi-device routing** | Stream to up to **16 devices** at once, **Solo / All** toggle, `Re-sync`, `Hide` (masks code + QR), `Lock pairing`, per-device disconnect |
| **Desktop & Android UI** | Per-Monitor V2 DPI-aware GDI+ **BitChord Liquid Glass** tray console + lightweight Android foreground playback service with wake/Wi-Fi locks |
| **Security by default** | Cert-pinned **TLS 1.3** pairing (TLS 1.2 for API 24–27), **ChaCha20-Poly1305 AEAD** UDP, replay window, constant-time checks, **5 fails / 60s → HTTP 429**, ephemeral keys rotated on every reconnect |

---

## Architecture

```mermaid
flowchart LR
    A["Windows 11 Audio"] --> B["Laptop Speakers (t = 0)"]
    A --> C["WASAPI Loopback"]
    C --> D["DSP: Spatial 3D · EQ · Limiter"]
    D --> E["libopus 1.5.2 (20 ms, FEC)"]
    E --> F["ChaCha20-Poly1305 UDP :65531"]
    F --> G["Android #1 (Jitter Buffer + Sync)"]
    F --> H["Android #2 (Jitter Buffer + Sync)"]
    P["TLS 1.3 Pairing :65530 · QR / mDNS"] -.-> G
    P -.-> H
```

See [docs/protocol.md](docs/protocol.md) for the exact wire format, ports, nonces, and rate limits.

---

## Build from Source

**Prerequisites:** Rust + CMake/MSVC (Windows), JDK 17 + Android SDK/NDK r28c (Android).

```powershell
# 1. Fetch & SHA-256 verify official libopus 1.5.2
./scripts/fetch-opus.ps1   # Linux/macOS: ./scripts/fetch-opus.sh

# 2. Windows server (tests, lint, release exe)
cargo test --manifest-path server/Cargo.toml
cargo clippy --manifest-path server/Cargo.toml --all-targets -- -D warnings
cargo build --manifest-path server/Cargo.toml --release

# 3. Android client (unit tests, lint, APK)
android\gradlew.bat -p android testDebugUnitTest lintDebug assembleDebug

# 4. Optional Python E2E harness
python tests/e2e/run_e2e.py
```

For a signed release APK, set environment variables (never commit keys):
`DUOSOUND_KEYSTORE`, `DUOSOUND_KEYSTORE_PASS`, `DUOSOUND_KEY_ALIAS`, `DUOSOUND_KEY_PASS`, then run `android\gradlew.bat -p android assembleRelease`.

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| `5000ms` timeout connecting to IP | Use the real Wi-Fi IP shown in DuoSound (or scan QR) — avoid virtual NICs (`WSL`, `vgate0`) |
| Times out on the right Wi-Fi IP | Click **Allow Firewall** in DuoSound tray (hotspot Wi-Fi is often classified as *Public*) |
| Still blocked on hotspot | Disable AP / client isolation on your hotspot, or enable **Windows Mobile Hotspot** on the laptop |
| Audio stops when screen locks | Set DuoSound battery optimization to **Unrestricted** (Samsung) / **No restrictions** (Xiaomi) |
| Audio cuts when plugging headphones | Automatic WASAPI loopback hot-swap handles it (~80 ms fade) |

---

## Verification

| Check | Result |
|---|---|
| Server unit + E2E audio/crypto | `19 / 19` lib tests + E2E passed (`71.7 dB` L / `50.8 dB` R SNR, `65.3 dB` L / `50.5 dB` R with Room3d + 200% boost, 0 clipped) |
| Server lint & release | `clippy -D warnings` clean · ~6.5 MB `.exe` (static `libopus 1.5.2`) |
| Android tests & alignment | `7 / 7` JVM tests · R8 APK v2/v3 signed · **16 KB ELF aligned** (`arm64-v8a`, `armeabi-v7a`, `x86_64`) |
| Latency note | Automated loopback measured `1–7 ms` RTT; real Wi-Fi target is **30–70 ms** (`< 150 ms`) |

Full verification log: [TEST_REPORT.md](TEST_REPORT.md).

---

## License

Licensed under **Apache-2.0** — see [LICENSE](LICENSE).
- Audio codec: official **libopus 1.5.2** (BSD-3-Clause)
- QR scanner: **zxing-android-embedded** (Apache-2.0)
- Reference design studied: [`mkckr0/audio-share`](https://github.com/mkckr0/audio-share) (Apache-2.0)
