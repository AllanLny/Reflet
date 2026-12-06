//! Headless entry point for diagnostics and CI checks.
fn main() {
    if std::env::args().any(|argument| argument == "probe") {
        if let Err(error) = reflet_session::console::probe_console() {
            eprintln!("probe: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "connect") {
        if let Err(error) = reflet_session::console::run_console_stream() {
            eprintln!("console: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "stream") {
        if let Err(error) = reflet_session::run_loopback_stream() {
            eprintln!("stream: {error}");
            std::process::exit(1);
        }
        return;
    }
    println!(
        "reflet {} (rust core {})",
        env!("CARGO_PKG_VERSION"),
        reflet_core::version()
    );
}
