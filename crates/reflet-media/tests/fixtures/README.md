# Media test fixtures

`hevc_64x64.h265` is a 12-frame Annex B HEVC stream (64x64, 8-bit 4:2:0,
VPS/SPS/PPS followed by one NAL per frame). It was generated locally with
Apple VideoToolbox solely to exercise the decoder glue and the YUV to RGBA
conversion; it contains no third-party content.

`../../src/opus.rs` embeds the first packet of the official Opus RFC 8251
test vector 01 (`opus_testvectors`, opus-codec.org) to validate the Opus
decoder wiring. The packet is public conformance data, not application data.
