//! Process-level E2E test for `reflet stream --headless`.

use std::process::Command;

fn parse_summary(stdout: &str) -> serde_json::Value {
    let line = stdout
        .lines()
        .find(|line| line.starts_with("reflet-headless: "))
        .expect("summary line");
    serde_json::from_str(line.trim_start_matches("reflet-headless: ")).expect("summary json")
}

#[test]
fn cli_stream_headless_runs_loopback_end_to_end() {
    let data_dir = std::env::temp_dir().join(format!("reflet-cli-headless-{}", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_reflet"))
        .args(["stream", "--headless", "--seconds", "0.2"])
        .env("REFLET_HEADLESS", "1")
        .env("REFLET_FORCE_LOOPBACK", "1")
        .env("REFLET_NULL_AUDIO", "1")
        .env("REFLET_DATA_DIR", &data_dir)
        .output()
        .expect("run reflet");
    let _ = std::fs::remove_dir_all(&data_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    let summary = parse_summary(&stdout);
    assert_eq!(summary["frames_decoded"], 12, "stdout: {stdout}");
    assert!(
        summary["frames_presented"].as_u64().unwrap_or(0) >= 1,
        "stdout: {stdout}"
    );
    assert!(
        summary["audio_decoded_samples"].as_u64().unwrap_or(0) > 0,
        "stdout: {stdout}"
    );
    assert!(
        !summary["decoder"].as_str().unwrap_or("").is_empty(),
        "stdout: {stdout}"
    );
    assert_eq!(summary["audio_device"], false, "stdout: {stdout}");
}
