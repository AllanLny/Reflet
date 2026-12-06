# Loopback media assets

`loopback.h265` is the 12-frame 64x64 HEVC stream used by the media tests.
`loopback_audio.opus` is a sequence of 100 packets from the official Opus
RFC 8251 test vector 01 (opus-codec.org), length-prefixed for parsing.

They let the session layer exercise the real decoders and output path before
the console transport is ported. The loopback source is not part of the
console protocol.
