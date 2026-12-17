# Media test fixtures

`hevc_64x64.h265` is a 12-frame Annex B HEVC stream (64x64, 8-bit 4:2:0,
VPS/SPS/PPS followed by one NAL per frame). It was generated locally with
Apple VideoToolbox solely to exercise the decoder glue and the YUV to RGBA
conversion; it contains no third-party content.

`../../src/opus.rs` embeds the first packet of the official Opus RFC 8251
test vector 01 (`opus_testvectors`, opus-codec.org) to validate the Opus
decoder wiring. The packet is public conformance data, not application data.

The ignored test `video::tests::platform_decoder_keeps_up_with_1080p60` expects
`REFLET_E2E_1080P_H265` to point at a local 1080p HEVC Annex B clip (with
`REFLET_E2E_WIDTH` / `REFLET_E2E_HEIGHT` overriding the default 1920x1080
dimensions). No large clip is committed to the repository.
