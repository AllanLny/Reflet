# Reflet

Reflet mirrors a PlayStation 5 on your computer, locally. No cloud, no account
on a third-party server: the console talks to your machine directly.

The project is being rewritten in Rust with a Dioxus frontend for macOS,
Windows and Linux.

## Layout

| Path | Role |
|---|---|
| `crates/reflet-core` | Protocol, crypto and session state, OS independent |
| `crates/reflet-media` | Video, audio and input traits plus platform backends |
| `crates/reflet-stream-window` | Native winit + wgpu surface for low-latency video |
| `crates/reflet-ui` | Dioxus app: onboarding, console home, settings, HUD |
| `crates/reflet-cli` | Headless client for tests, debugging and power users |

## Status

The Rust migration is in progress, phase by phase:

- **Phase 0 — repository and CI/CD:** done. CI runs formatting, clippy and
  tests on macOS, Windows and Linux; `v*` tags build checksummed release
  artifacts.
- **Phase 1 — Dioxus shell:** done. Console home, onboarding, stream settings,
  light/auto/dark themes, and the native winit + wgpu stream surface.
- **Phase 2 — protocol core:** the local-network session path is ported with
  tests: RpCrypt (byte-exact), HTTP/CTRL framing,
  Takion handshake, BIG/BANG, STREAMINFO, the AV/feedback loop and the
  launch spec. `cargo run -p reflet-cli -- probe` prints the negotiated
  session. PSN account authentication and the account console list are ported:
  OAuth refresh/code exchange, account resolution and the console list, with a
  `reflet psn` diagnostic command. Remaining: the PSN remote-play data exchange,
  WebSocket/holepunch, PSN registration and the PSN media stream. RUDP framing,
  nested messages and the INIT/COOKIE/SESSION/ACK handshake are ported with
  tests.
- **Phase 3 — media:** done. Controller input through a dedicated macOS IOHID
  service (GameController is no longer on the input path), stereo output through
  cpal, pure-Rust Opus decoding, pure-Rust HEVC decoding with BT.709 conversion,
  and the native wgpu surface with aspect-fit letterboxing. The stream window
  shows a live HUD (video fps and resolution); press `H` to toggle it. Try the
  real decode path with `cargo run -p reflet-cli -- stream`.
- **Phase 4 — UI wiring:** done for the shell. Settings, consoles and the last
  session persist in the platform data directory; the onboarding wizard saves a
  console; Play connects to the configured console when credentials exist and
  falls back to the loopback media session otherwise, passing the quality and
  audio settings through; Settings exposes diagnostics and the logs folder;
  keyboard focus rings, labels, reduced-motion support and the narrow-window
  layout are in place. The window closes cleanly when the console ends the
  session. A PSN account page signs in, validates the OAuth redirect code, lists
  the account consoles and stores the refresh token locally (0600, never in the
  source tree).
- **Phase 5 — cross-platform validation and cleanup:** in progress. The PSN
  account flow is validated live (account resolved, console PS5-379 listed with
  Remote Play enabled); PSN session setup, WebSocket/holepunch, RUDP registration
  and CTRL/DATA transport are implemented. Live streaming still depends on the
  console's Remote Play service accepting the session.
  The local
  handshake, BIG/BANG key exchange, STREAMINFO and real HEVC/Opus decoding are
  validated against the console. The Takion control channel now reorders and
  reassembles data, acknowledges complete messages, echoes server heartbeats and
  retransmits unacknowledged control packets; feedback uses a newest-first
  history window with idempotent tail resends. Live validation of a session
  longer than four minutes still requires an awake, signed-in console.

## Build

The Rust toolchain is pinned in `rust-toolchain.toml` (stable).

```sh
cargo test --workspace
cargo run -p reflet-cli
cargo build --release --workspace
./scripts/package_macos.sh
```

On macOS, `build/Reflet.app/Contents/MacOS/reflet doctor --controllers` reports
whether IOHID sees a controller and how many reports/transitions it received.
`reflet doctor --decoder` and `reflet doctor --audio` check the platform video
decoder and the default audio output on both macOS and Windows.

Local end-to-end checks (pooling unit tests, decoder parity, loopback binaries,
fake-console session E2E, diagnostics and a native window smoke):

```sh
bash scripts/e2e_macos.sh
powershell -ExecutionPolicy Bypass -File scripts/e2e_windows.ps1
```

`reflet stream --headless --seconds 0.3` runs the loopback stream without a
window and prints a `reflet-headless:` JSON summary (set `REFLET_NULL_AUDIO=1`
when no audio device is available).


## Releases

Tagging `v*` triggers the release workflow: macOS, Windows and Linux artifacts
are built, archived with SHA-256 checksums, and attached to a draft GitHub
release. The macOS artifacts include a signed `Reflet.app` inside a `.dmg`
(both `aarch64-apple-darwin` and `x86_64-apple-darwin`).

If the release is ad-hoc signed (no Apple Developer ID secrets configured in
the repository), macOS blocks the first launch with "Apple could not verify
Reflet": open **System Settings → Privacy & Security → Open Anyway**, or run
`xattr -dr com.apple.quarantine /Applications/Reflet.app` after dragging the app
to Applications. Configuring the `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`,
`APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD`
secrets makes CI sign with a Developer ID and notarize the DMG, which removes
the prompt. Every push and pull request runs formatting, clippy and tests on the
three operating systems.

## Legal

Reflet is an independent interoperability project. It is not affiliated with,
endorsed by, or sponsored by Sony Interactive Entertainment. PlayStation and
DualSense are trademarks of Sony Interactive Entertainment.

The protocol implementation is derived from reverse engineering and from the
chiaki project, which is licensed under AGPL-3.0-only with the OpenSSL
exception. Reflet is distributed under the same license; see
[LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
