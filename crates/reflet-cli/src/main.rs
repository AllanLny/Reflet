//! Headless entry point for diagnostics and CI checks.
fn main() {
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
