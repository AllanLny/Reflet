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
- CMake 3.20+ for the legacy C++ reference under `legacy/`.

## Commands

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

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
