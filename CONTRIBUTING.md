# Contributing

Thanks for your interest in Reflet.

## Ground rules

- Keep protocol and media code out of the UI crate. `reflet-ui` renders state
  and sends intents; `reflet-core` owns the protocol and session.
- Preserve caller-selected inputs. Never silently replace a resolution, a
  bitrate, an address, or a signing identity.
- Evidence beats guesses. Any protocol claim should come with a capture, a
  chiaki reference, or a test vector.
- Do not commit console captures, PSN tokens, session logs, controller serial
  numbers, or credentials.

## Toolchain

- Rust stable, pinned by `rust-toolchain.toml` (rustfmt and clippy).

## Commands

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo build --release --workspace
```

## Tests

The default suite needs no console, controller or audio device. It covers unit
tests, decoder fixture parity tests, the headless loopback runs of the real
`reflet` / `reflet-ui` binaries and the in-process fake-console protocol E2E
test.

Local end-to-end scripts run the hardware-facing paths on the two target
platforms:

```sh
bash scripts/e2e_macos.sh
powershell -ExecutionPolicy Bypass -File scripts/e2e_windows.ps1
```

Relevant environment variables:

- `REFLET_E2E_REQUIRE_DECODER=1` fails instead of skipping when the platform
  hardware decoder (Media Foundation / VideoToolbox) is missing.
- `REFLET_E2E_GPU=1` fails when no wgpu adapter is available for the offscreen
  shader test.
- `REFLET_E2E_AUDIO=1` fails a headless run when no real audio output opens.
- `REFLET_E2E_HID=1` makes `doctor --controllers` fail when no controller is
  detected.
- `REFLET_E2E_1080P_H265=/path/clip.h265` runs the ignored 1080p60 decode
  budget test.
- `REFLET_NULL_AUDIO=1` uses a null audio sink for headless CI runs.
- `REFLET_HEADLESS=1` and `REFLET_HEADLESS_MS` run the loopback stream without
  a window and print a `reflet-headless:` JSON summary.

Useful diagnostics: `reflet doctor --decoder`, `--audio`, `--controllers`,
`--all` and `--strict`.

## Pull requests

- One concern per PR. Protocol fixes need a test vector.
- Run the full matrix locally when possible; CI must be green on macOS,
  Windows and Linux.
- Conventional Commit subjects (`feat:`, `fix:`, `refactor:`, `docs:`,
  `test:`, `build:`, `ci:`). Explain the user-visible effect.
- Do not commit binaries, build directories, or local planning notes.

## Releases

Maintainers tag `v*` commits. The release workflow builds and uploads
artifacts as a draft; review the artifacts and checksums before publishing.
