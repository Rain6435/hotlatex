/// WASM-safe monotonic clock wrapper avoiding `std::time::Instant::now()` traps on
/// `wasm32-unknown-unknown`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
}

impl Clock {
    /// Captures the current monotonic timestamp (no-op on `wasm32`).
    #[inline]
    pub(crate) fn now() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }
    }

    /// Returns elapsed microseconds since [`Clock::now`], or `0` on `wasm32`.
    #[inline]
    pub(crate) fn elapsed_us(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_micros() as u64
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}
