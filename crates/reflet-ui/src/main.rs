#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! Dioxus desktop binary.
fn main() {
    if let Err(error) = reflet_session::diagnostics::request_input_monitoring() {
        eprintln!("input monitoring: {error}");
    }
    if std::env::args().any(|argument| argument == "doctor")
        && std::env::args().any(|argument| argument == "--controllers")
    {
        if let Err(error) = reflet_session::diagnostics::controllers() {
            eprintln!("doctor: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "--stream") {
        if let Err(error) = reflet_session::run_stream() {
            eprintln!("stream: {error}");
            std::process::exit(1);
        }
        return;
    }
    reflet_ui::launch();
}
