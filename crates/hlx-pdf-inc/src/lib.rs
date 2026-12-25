#![forbid(unsafe_code)]
//! ISO 32000-2 incremental PDF updater, balanced page tree, and compliant export compactor.
//!
//! All fallible operations in this crate return typed [`PdfError`] values rather than panicking
//! on corrupt PDFs, invalid fonts, or compliance violations.

use thiserror::Error;

/// Error type for incremental PDF generation and compaction operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PdfError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-pdf-inc operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::PdfError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!PdfError::NotImplemented.to_string().is_empty());
    }
}
