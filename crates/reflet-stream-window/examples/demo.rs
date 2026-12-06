//! Opens the native stream window for a manual check.
fn main() {
    if let Err(error) = reflet_stream_window::open_demo_window() {
        eprintln!("reflet stream window: {error}");
        std::process::exit(1);
    }
}
