#!/usr/bin/env python3
"""DuoSound v2 automated E2E runner.
Executes the Rust E2E integration suite (real TLS 1.3 cert pinning, real rate-limit 429,
real encrypted ChaCha20-Poly1305 UDP, real libopus 1.5.2 decode, 440 Hz L / 880 Hz R
frequency/SNR/clipping checks, latency measurement, two simultaneous clients, silence
keepalive, server restart + /api/reconnect key rotation, and malformed packet rejection).
"""
import json
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SERVER_TOML = ROOT / "server" / "Cargo.toml"
OUT_DIR = ROOT / "tests" / "e2e" / "out"
OUT_DIR.mkdir(parents=True, exist_ok=True)


def run(cmd):
    print(f"> {' '.join(str(c) for c in cmd)}", flush=True)
    t0 = time.monotonic()
    proc = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=True)
    elapsed = round(time.monotonic() - t0, 2)
    if proc.stdout:
        print(proc.stdout, flush=True)
    if proc.stderr:
        print(proc.stderr, file=sys.stderr, flush=True)
    return proc.returncode, elapsed, proc.stdout + "\n" + proc.stderr


def main():
    cmd = [
        "cargo",
        "test",
        "--manifest-path",
        str(SERVER_TOML),
        "--test",
        "e2e_integration",
        "--",
        "--nocapture",
        "--test-threads=1",
    ]
    code, elapsed, output = run(cmd)
    report = {
        "command": " ".join(cmd),
        "exit_code": code,
        "duration_s": elapsed,
        "passed": code == 0,
    }
    report_path = OUT_DIR / "e2e_result.json"
    report_path.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(f"\nSaved E2E summary to {report_path} (passed={report['passed']}, {elapsed}s)")
    sys.exit(code)


if __name__ == "__main__":
    main()
