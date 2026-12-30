use std::sync::LazyLock;
use std::time::Instant;

use colored::Colorize;

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| cu::env_var("VIKING_PROFILER").unwrap_or_default() == "1");

pub use viking_macro::profiler;

/// A profiler that automatically prints the time if `RUST_LOG=debug` (or higher)
/// or `VIKING_PROFILER=1`
pub struct Profiler {
    pub label: String,
    start_time: Instant,
    elapsed_ms: Option<u128>,
}
impl Profiler {
    pub fn new(label: String) -> Self {
        Self {
            label,
            start_time: Instant::now(),
            elapsed_ms: None,
        }
    }
    /// Current elapsed milliseconds. Does not end the profiling section
    pub fn current_ms(&self) -> u128 {
        self.start_time.elapsed().as_millis()
    }
    /// Finish and return the number of milliseconds
    pub fn done_ms(mut self) -> u128 {
        self.finish_and_update_elapsed()
    }
    fn finish_and_update_elapsed(&mut self) -> u128 {
        match &mut self.elapsed_ms {
            Some(x) => *x,
            None => {
                let x = self.start_time.elapsed().as_millis();
                self.elapsed_ms = Some(x);
                x
            }
        }
    }
}
impl Drop for Profiler {
    fn drop(&mut self) {
        let ms = self.finish_and_update_elapsed();
        if *ENABLED {
            eprintln!(
                "{}",
                format!("[PROFILER] {}: {}ms", self.label, ms).dimmed()
            );
        } else {
            cu::debug!("[PROFILER] {}: {}ms", self.label, ms);
        }
    }
}
