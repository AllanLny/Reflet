# Reflet

Reflet mirrors a PlayStation 5 on your computer, locally. No cloud, no account
on a third-party server: the console talks to your machine directly.

The project is being rewritten in Rust with a Dioxus frontend for macOS,
Windows and Linux. The previous native macOS client lives under
[legacy/](legacy/) and remains the reference implementation until the Rust
client reaches parity.

## Layout

| Path | Role |
|---|---|
| `crates/reflet-core` | Protocol, crypto and session state, OS independent |
| `crates/reflet-media` | Video, audio and input traits plus platform backends |
| `crates/reflet-stream-window` | Native winit + wgpu surface for low-latency video |
| `crates/reflet-ui` | Dioxus app: onboarding, console home, settings, HUD |
| `crates/reflet-cli` | Headless client for tests, debugging and power users |
| `legacy/` | The previous C++ implementation, kept as the behavioural oracle |

## Status

The Rust migration is in progress, phase by phase:

- **Phase 0 — repository and CI/CD:** done. CI runs formatting, clippy and
  tests on macOS, Windows and Linux; `v*` tags build checksummed release
  artifacts.
- **Phase 1 — Dioxus shell:** done. Console home, onboarding, stream settings,
  light/auto/dark themes, and the native winit + wgpu stream surface.
- **Phase 2 — protocol core:** crypto, GKCrypt, feedback encoding, Takion
  headers and AV parsing, protobuf messages, ECDH and the launch spec are
  ported with tests. Remaining: RUDP/transport, the CTRL channel, the
  registration cipher, and the PSN stack.
- **Phase 3 — media:** done. Controller input through gilrs, stereo output
  through cpal, pure-Rust Opus decoding, pure-Rust HEVC decoding with BT.709
  conversion, and the native wgpu surface with aspect-fit letterboxing. The
  stream window shows a live HUD (video fps and resolution); press `H` to
  toggle it. Try the real decode path with `cargo run -p reflet-cli -- stream`.
- **Phase 4 — UI wiring:** done for the shell. Settings, consoles and the last
  session persist in the platform data directory; the onboarding wizard saves a
  console (the handshake completes with the console transport); Play launches
  the stream process and reports streaming state; Settings exposes the audio
  controls, diagnostics and the logs folder; keyboard focus rings, labels,
  reduced-motion support and the narrow-window layout are in place. The real
  console session still depends on the phase 2 transport and PSN stack.
- **Phase 5 — cross-platform validation and cleanup:** pending.

## Build

The Rust toolchain is pinned in `rust-toolchain.toml` (stable).

```sh
cargo test --workspace
cargo run -p reflet-cli
cargo build --release --workspace
```

The reference C++ app still builds on macOS:

```sh
cmake -S legacy -B build-legacy -DCMAKE_BUILD_TYPE=Release
cmake --build build-legacy -j 3
./build-legacy/reflet_tests
```

## Releases

Tagging `v*` triggers the release workflow: macOS, Windows and Linux artifacts
are built, archived with SHA-256 checksums, and attached to a draft GitHub
release. Every push and pull request runs formatting, clippy and tests on the
three operating systems.

## Legal

Reflet is an independent interoperability project. It is not affiliated with,
endorsed by, or sponsored by Sony Interactive Entertainment. PlayStation and
DualSense are trademarks of Sony Interactive Entertainment.

The protocol implementation is derived from reverse engineering and from the
chiaki project, which is licensed under AGPL-3.0-only with the OpenSSL
exception. Reflet is distributed under the same license; see
[LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
