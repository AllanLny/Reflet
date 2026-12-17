//! Process-level E2E test for `reflet-ui --stream` in headless loopback mode.

use std::process::Command;

#[test]
fn ui_stream_flag_headless_runs_loopback_end_to_end() {
    let data_dir = std::env::temp_dir().join(format!("reflet-ui-headless-{}", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_reflet-ui"))
        .arg("--stream")
        .env("REFLET_HEADLESS", "1")
        .env("REFLET_HEADLESS_MS", "200")
        .env("REFLET_FORCE_LOOPBACK", "1")
        .env("REFLET_NULL_AUDIO", "1")
        .env("REFLET_DATA_DIR", &data_dir)
        .output()
        .expect("run reflet-ui");
    let _ = std::fs::remove_dir_all(&data_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    let line = stdout
        .lines()
        .find(|line| line.starts_with("reflet-headless: "))
        .unwrap_or_else(|| panic!("missing summary line; stdout: {stdout} stderr: {stderr}"));
    let summary: serde_json::Value =
        serde_json::from_str(line.trim_start_matches("reflet-headless: ")).expect("summary json");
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
