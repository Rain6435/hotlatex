//! Portable monotonic/elapsed timing helper for native and `wasm32` hosts.

/// Elapsed millisecond timer backed by `std::time::Instant` on native targets and
/// `js_sys::Date::now()` on `wasm32`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
    #[cfg(target_arch = "wasm32")]
    start_ms: f64,
}

impl Clock {
    /// Captures the current timestamp.
    #[inline]
    pub(crate) fn now() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
            #[cfg(target_arch = "wasm32")]
            start_ms: js_sys::Date::now(),
        }
    }

    /// Returns elapsed milliseconds since [`Self::now`] as a non-negative `f32`.
    #[inline]
    pub(crate) fn elapsed_ms_f32(&self) -> f32 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            (self.start.elapsed().as_secs_f64() * 1000.0) as f32
        }
        #[cfg(target_arch = "wasm32")]
        {
            (js_sys::Date::now() - self.start_ms).max(0.0) as f32
        }
    }
}
