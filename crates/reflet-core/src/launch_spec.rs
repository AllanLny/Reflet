//! Launch specification sent in the BIG message.
//!
//! The console negotiates resolution, frame rate, bitrate and HDR from this
//! JSON document. The Rust port keeps the reference layout, including field
//! order, because the console is sensitive to the exact document.

use crate::crypto::base64_encode;

/// Stream mode negotiated at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchMode {
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Frame rate.
    pub fps: u32,
    /// Maximum video bitrate.
    pub max_bitrate_kbps: u32,
    /// HDR requested.
    pub hdr: bool,
}

const SESSION_ID: &str = "sessionId4321";
const PORTS: [u32; 2] = [53, 2053];

/// Builds the launch spec JSON for one console.
pub fn build_launch_spec(
    mode: &LaunchMode,
    mtu: u32,
    rtt_ms: u32,
    ps5: bool,
    handshake_key: &[u8],
) -> String {
    let mut spec = String::from("{");
    spec.push_str("\"sessionId\":\"");
    spec.push_str(SESSION_ID);
    spec.push_str("\",");
    spec.push_str("\"streamResolutions\":[{\"resolution\":{\"width\":");
    spec.push_str(&mode.width.to_string());
    spec.push_str(",\"height\":");
    spec.push_str(&mode.height.to_string());
    spec.push_str("},\"maxFps\":");
    spec.push_str(&mode.fps.to_string());
    spec.push_str(",\"score\":10}],");
    spec.push_str("\"network\":{\"bwKbpsSent\":");
    spec.push_str(&mode.max_bitrate_kbps.to_string());
    spec.push_str(",\"bwLoss\":0.001000,\"mtu\":");
    spec.push_str(&mtu.to_string());
    spec.push_str(",\"rtt\":");
    spec.push_str(&rtt_ms.to_string());
    spec.push_str(",\"ports\":[");
    spec.push_str(&PORTS[0].to_string());
    spec.push(',');
    spec.push_str(&PORTS[1].to_string());
    spec.push_str("]},");
    spec.push_str("\"slotId\":1,");
    spec.push_str(
        "\"appSpecification\":{\"minFps\":30,\"minBandwidth\":0,\"extTitleId\":\"ps3\",\"version\":1,\"timeLimit\":1,\"startTimeout\":100,\"afkTimeout\":100,\"afkTimeoutDisconnect\":100},",
    );
    spec.push_str(
        "\"konan\":{\"ps3AccessToken\":\"accessToken\",\"ps3RefreshToken\":\"refreshToken\"},",
    );
    spec.push_str(
        "\"requestGameSpecification\":{\"model\":\"bravia_tv\",\"platform\":\"android\",\"audioChannels\":\"5.1\",\"language\":\"sp\",\"acceptButton\":\"X\",\"connectedControllers\":[\"xinput\",\"ds3\",\"ds4\"],\"yuvCoefficient\":\"bt601\",\"videoEncoderProfile\":\"hw4.1\",\"audioEncoderProfile\":\"audio1\"",
    );
    if ps5 {
        spec.push_str(",\"adaptiveStreamMode\": \"resize\"");
    }
    spec.push_str("},");
    spec.push_str(
        "\"userProfile\":{\"onlineId\":\"psnId\",\"npId\":\"npId\",\"region\":\"US\",\"languagesUsed\":[\"en\",\"jp\"]},",
    );
    spec.push_str("\"videoCodec\":\"hevc\",");
    spec.push_str("\"dynamicRange\":\"");
    spec.push_str(if mode.hdr { "HDR" } else { "SDR" });
    spec.push_str("\",");
    spec.push_str("\"handshakeKey\":\"");
    spec.push_str(&base64_encode(handshake_key));
    spec.push_str("\"}");
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_contains_negotiated_values() {
        let mode = LaunchMode {
            width: 1920,
            height: 1080,
            fps: 60,
            max_bitrate_kbps: 50_000,
            hdr: true,
        };
        let spec = build_launch_spec(&mode, 1200, 8, true, &[0xab; 16]);
        assert!(spec.contains(r#""width":1920,"height":1080"#));
        assert!(spec.contains(r#""maxFps":60"#));
        assert!(spec.contains(r#""bwKbpsSent":50000"#));
        assert!(spec.contains(r#""mtu":1200"#));
        assert!(spec.contains(r#""rtt":8"#));
        assert!(spec.contains(r#""audioChannels":"5.1""#));
        assert!(spec.contains(r#""adaptiveStreamMode": "resize""#));
        assert!(spec.contains(r#""dynamicRange":"HDR""#));
        assert!(spec.contains(&format!(
            r#""handshakeKey":"{}""#,
            base64_encode(&[0xab; 16])
        )));
    }

    #[test]
    fn ps4_spec_has_no_adaptive_mode_and_sdr_is_explicit() {
        let mode = LaunchMode {
            width: 1280,
            height: 720,
            fps: 30,
            max_bitrate_kbps: 15_000,
            hdr: false,
        };
        let spec = build_launch_spec(&mode, 1000, 5, false, &[]);
        assert!(!spec.contains("adaptiveStreamMode"));
        assert!(spec.contains(r#""dynamicRange":"SDR""#));
        assert!(spec.starts_with('{') && spec.ends_with('}'));
    }
}
