use std::any::Any;
use std::cell::RefCell;
use std::ffi::{CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

use hlx_engine::EngineError;
use hlx_pdf_inc::PdfError;
use hlx_render::RenderError;
use thiserror::Error;

/// Status code returned by fallible `hlx_*` C ABI functions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxStatus {
    /// Operation succeeded.
    HLX_OK = 0,
    /// A required pointer argument was `NULL`.
    HLX_ERR_NULL_PTR = 1,
    /// A string or byte slice argument was not valid UTF-8.
    HLX_ERR_INVALID_UTF8 = 2,
    /// A virtual filesystem error occurred.
    HLX_ERR_VFS = 3,
    /// Document compilation, parsing, scene, or spatial indexing failed.
    HLX_ERR_COMPILE = 4,
    /// Incremental PDF generation or manipulation failed.
    HLX_ERR_PDF = 5,
    /// Export violated a requested PDF/A-4 or PDF/UA-2 compliance rule.
    HLX_ERR_COMPLIANCE = 6,
    /// Rasterization or tile cache operation failed.
    HLX_ERR_RENDER = 7,
    /// An unexpected internal panic was caught at the FFI boundary.
    HLX_ERR_INTERNAL_PANIC = 8,
    /// An argument value was invalid or out of range.
    HLX_ERR_INVALID_ARG = 9,
}

/// Internal typed error enum for FFI boundary validation and conversion.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum FfiError {
    /// A required pointer argument was `NULL`.
    #[error("null pointer argument: {0}")]
    NullPointer(&'static str),
    /// A string or byte buffer was not valid UTF-8.
    #[error("invalid UTF-8 in {0}: {1}")]
    InvalidUtf8(&'static str, String),
    /// An argument value was invalid or out of range.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Error propagated from `hlx-engine`.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// Error propagated from `hlx-pdf-inc`.
    #[error(transparent)]
    Pdf(#[from] PdfError),
    /// Error propagated from `hlx-render`.
    #[error(transparent)]
    Render(#[from] RenderError),
}

impl FfiError {
    /// Converts this error into an `(HlxStatus, message)` pair for thread-local reporting.
    #[must_use]
    pub fn into_status_message(self) -> (HlxStatus, String) {
        match self {
            Self::NullPointer(_) => (HlxStatus::HLX_ERR_NULL_PTR, self.to_string()),
            Self::InvalidUtf8(_, _) => (HlxStatus::HLX_ERR_INVALID_UTF8, self.to_string()),
            Self::InvalidArgument(_) => (HlxStatus::HLX_ERR_INVALID_ARG, self.to_string()),
            Self::Engine(err) => map_engine_error(err),
            Self::Pdf(err) => map_pdf_error(err),
            Self::Render(err) => map_render_error(err),
        }
    }
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn sanitize_c_string(msg: String) -> CString {
    if !msg.as_bytes().contains(&0)
        && let Ok(c) = CString::new(msg.as_bytes())
    {
        return c;
    }
    let cleaned = msg.replace('\0', " ");
    CString::new(cleaned).unwrap_or_default()
}

/// Stores a diagnostic message in thread-local storage for `hlx_last_error_message`.
pub(crate) fn set_last_error(msg: impl Into<String>) {
    let cstr = sanitize_c_string(msg.into());
    let _ = LAST_ERROR.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = cstr;
        }
    });
}

/// Clears the thread-local error message.
pub(crate) fn clear_last_error() {
    let _ = LAST_ERROR.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = CString::default();
        }
    });
}

/// Returns a pointer to the null-terminated thread-local diagnostic message.
///
/// The pointer remains valid on the calling thread until the next `hlx_*` status call
/// modifies the thread-local error slot. Never returns `NULL`.
pub(crate) fn last_error_ptr() -> *const c_char {
    LAST_ERROR
        .try_with(|cell| match cell.try_borrow() {
            Ok(slot) => slot.as_ptr(),
            Err(_) => c"".as_ptr(),
        })
        .unwrap_or_else(|_| c"".as_ptr())
}

fn panic_payload_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("internal panic: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("internal panic: {s}")
    } else {
        "internal panic".to_owned()
    }
}

/// Executes a fallible FFI body inside `catch_unwind`, updating thread-local error storage.
pub(crate) fn ffi_guard<F>(f: F) -> HlxStatus
where
    F: FnOnce() -> Result<(), (HlxStatus, String)>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            clear_last_error();
            HlxStatus::HLX_OK
        }
        Ok(Err((status, msg))) => {
            set_last_error(msg);
            status
        }
        Err(payload) => {
            set_last_error(panic_payload_message(payload));
            HlxStatus::HLX_ERR_INTERNAL_PANIC
        }
    }
}

/// Executes a non-status FFI body inside `catch_unwind`, preserving any prior error message
/// unless a panic occurs.
pub(crate) fn ffi_guard_val<T, F>(default: T, f: F) -> T
where
    F: FnOnce() -> T,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(payload) => {
            set_last_error(panic_payload_message(payload));
            default
        }
    }
}

/// Maps an [`EngineError`] to its corresponding [`HlxStatus`] and message.
pub(crate) fn map_engine_error(err: EngineError) -> (HlxStatus, String) {
    let msg = err.to_string();
    let status = match err {
        EngineError::Vfs(_) => HlxStatus::HLX_ERR_VFS,
        EngineError::Pdf(PdfError::ComplianceViolation(_)) => HlxStatus::HLX_ERR_COMPLIANCE,
        EngineError::Pdf(_) => HlxStatus::HLX_ERR_PDF,
        EngineError::DocumentNotOpened | EngineError::InvalidConfig { .. } => {
            HlxStatus::HLX_ERR_INVALID_ARG
        }
        EngineError::Backend(_)
        | EngineError::TexBridge(_)
        | EngineError::EmptyCompileOutput
        | EngineError::Span(_)
        | EngineError::Scene(_)
        | EngineError::Spatial(_)
        | EngineError::WorkerTerminated => HlxStatus::HLX_ERR_COMPILE,
        _ => HlxStatus::HLX_ERR_COMPILE,
    };
    (status, msg)
}

/// Maps a [`PdfError`] to its corresponding [`HlxStatus`] and message.
pub(crate) fn map_pdf_error(err: PdfError) -> (HlxStatus, String) {
    let msg = err.to_string();
    let status = match err {
        PdfError::ComplianceViolation(_) => HlxStatus::HLX_ERR_COMPLIANCE,
        _ => HlxStatus::HLX_ERR_PDF,
    };
    (status, msg)
}

/// Maps a [`RenderError`] to its corresponding [`HlxStatus`] and message.
pub(crate) fn map_render_error(err: RenderError) -> (HlxStatus, String) {
    (HlxStatus::HLX_ERR_RENDER, err.to_string())
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;

    use super::{FfiError, HlxStatus, ffi_guard, last_error_ptr};

    #[test]
    fn ffi_guard_catches_panic_and_records_message() {
        let status = ffi_guard(|| -> Result<(), (HlxStatus, String)> {
            panic!("simulated ffi panic");
        });
        assert_eq!(status, HlxStatus::HLX_ERR_INTERNAL_PANIC);
        // SAFETY: `last_error_ptr()` always returns a valid null-terminated C string pointer.
        let msg = unsafe { CStr::from_ptr(last_error_ptr()) }
            .to_string_lossy()
            .into_owned();
        assert!(
            msg.contains("simulated ffi panic"),
            "unexpected error message: {msg}"
        );
    }

    #[test]
    fn ffi_error_maps_null_pointer() {
        let (st, msg) = FfiError::NullPointer("out_engine").into_status_message();
        assert_eq!(st, HlxStatus::HLX_ERR_NULL_PTR);
        assert!(msg.contains("out_engine"));
    }
}
