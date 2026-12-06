//! Headless entry point for diagnostics and CI checks.
fn main() {
    println!(
        "reflet {} (rust core {})",
        env!("CARGO_PKG_VERSION"),
        reflet_core::version()
    );
}
