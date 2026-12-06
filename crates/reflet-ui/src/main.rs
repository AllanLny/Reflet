//! Dioxus desktop binary.
fn main() {
    if std::env::args().any(|argument| argument == "--stream") {
        if let Err(error) = reflet_session::run_loopback_stream() {
            eprintln!("stream: {error}");
            std::process::exit(1);
        }
        return;
    }
    reflet_ui::launch();
}
