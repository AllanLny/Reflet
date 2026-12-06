# Notices

## Origin and interoperability

Reflet is a clean-room Rust implementation of the PS Remote Play protocol,
written for interoperability with a console you own. It is not affiliated with
Sony Interactive Entertainment. No Sony firmware, system software, or
proprietary assets are distributed in this repository.

The previous implementation under `legacy/` was built from protocol analysis of
[chiaki](https://github.com/thestr4ng3r/chiaki) and
[chiaki-ng](https://github.com/streetpea/chiaki-ng), both licensed under
AGPL-3.0 with the OpenSSL exception, and of the official PS Remote Play client.
Ported protocol logic remains a derivative work and is licensed under the same
terms.

## Third-party components

| Component | Role | License |
|---|---|---|
| chiaki / chiaki-ng | Protocol reference and the `rpcrypt` code vendored in `legacy/third_party` | AGPL-3.0 with OpenSSL exception |
| OpenSSL (via the platform) | Crypto primitives used by the legacy client | Apache-2.0 |
| Rust crates | Declared per crate in `Cargo.toml` | See their respective licences |

When the Rust media backends land, their dependencies (Opus, FFmpeg or platform
decoders, cpal, gilrs, wgpu) must be added to this table with their licenses
before a release is published.

## Trademarks

PlayStation, PS5 and DualSense are trademarks of Sony Interactive
Entertainment. They are used only to describe compatibility.
