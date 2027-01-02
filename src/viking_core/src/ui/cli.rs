use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::pyinterop::pre::*;

static DEBUG: AtomicBool = AtomicBool::new(false);

/// Check if the tool is running interactively
#[pyfunction]
pub fn is_interactive() -> bool {
    // probe with stdout is usually enough, just redirecting stdout
    // would make it non-interactive
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// Clear the terminal
#[pyfunction]
pub fn clear_terminal() {
    if is_debug() {
        // don't clear the terminal when debugging, otherwise some lines will be deleted
        return;
    }
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/ui.rs#L62
    crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
        crossterm::cursor::MoveTo(0, 0),
    )
    .unwrap_or(());
}

/// Initialize logging based on `RUST_LOG` environment variable.
pub fn init_logger() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // only display logging (especially debug/trace) if RUST_LOG is explicitly
        // set. This allows debugging with RUST_LOG=debug or trace but still
        // keeps our nice UI formatting when running normally
        let rust_log = cu::env_var("RUST_LOG").unwrap_or_default();
        if !rust_log.is_empty() {
            env_logger::init();
            if rust_log.contains("debug") || rust_log.contains("trace") {
                DEBUG.store(true, Ordering::Relaxed);
            }
        }
    });
}

/// Check if debug logging is enabled
pub fn is_debug() -> bool {
    DEBUG.load(Ordering::Relaxed)
}
