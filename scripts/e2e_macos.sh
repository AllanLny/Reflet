#!/usr/bin/env bash
# Local end-to-end checks on macOS (software suite + real hardware paths).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "== format / clippy / workspace tests =="
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets

echo "== platform decoder parity (VideoToolbox) =="
REFLET_E2E_REQUIRE_DECODER=1 cargo test -p reflet-media

echo "== wgpu offscreen shader test =="
REFLET_E2E_GPU=1 cargo test -p reflet-stream-window

if [[ -n "${REFLET_E2E_1080P_H265:-}" ]]; then
  echo "== 1080p60 decode budget =="
  REFLET_E2E_1080P_H265="$REFLET_E2E_1080P_H265" \
    cargo test -p reflet-media --lib -- --ignored
fi

echo "== doctor (platform decoder + real audio device) =="
unset REFLET_NULL_AUDIO || true
cargo run -q -p reflet-cli -- doctor --decoder --audio --strict

echo "== controller diagnostics =="
if [[ "${REFLET_E2E_HID:-0}" == "1" ]]; then
  cargo run -q -p reflet-cli -- doctor --controllers --strict
else
  cargo run -q -p reflet-cli -- doctor --controllers
fi

echo "== headless loopback with real audio =="
REFLET_FORCE_LOOPBACK=1 REFLET_HEADLESS=1 REFLET_E2E_AUDIO=1 REFLET_HEADLESS_MS=500 \
  cargo run -q -p reflet-cli -- stream --headless --seconds 0.5

echo "== native window smoke =="
REFLET_SMOKE_WINDOW_MS=1500 cargo run -q -p reflet-stream-window --example smoke_window

echo "macOS E2E complete"
