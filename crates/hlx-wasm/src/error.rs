//! Structured error types and JavaScript `Error` conversion for `hlx-wasm`.

use hlx_engine::EngineError;
use hlx_pdf_inc::{ComplianceIssue, ComplianceIssueKind, PdfError};
use hlx_render::RenderError;
use hlx_scene::SceneError;
use js_sys::{Error as JsError, Reflect};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wasm_bindgen::JsValue;

/// Structured PDF/A-4 or PDF/UA-2 compliance issue exposed in JS error details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmComplianceIssue {
    /// Machine-readable issue category (e.g., `"missingTitle"`, `"missingLanguage"`).
    pub kind: String,
    /// Human-readable description explaining how to resolve the issue.
    pub message: String,
    /// Optional 0-based page index containing the offending item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_index: Option<u32>,
    /// Optional stringified `ItemId` (stringified to avoid JS BigInt / 53-bit precision loss).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// Optional additional reason detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<ComplianceIssue> for WasmComplianceIssue {
    fn from(issue: ComplianceIssue) -> Self {
        let (kind, page_index, item_id, reason) = match issue.kind {
            ComplianceIssueKind::MissingTitle => ("missingTitle".to_owned(), None, None, None),
            ComplianceIssueKind::MissingLanguage => {
                ("missingLanguage".to_owned(), None, None, None)
            }
            ComplianceIssueKind::MissingFigureAltText {
                page_index,
                item_id,
            } => (
                "missingFigureAltText".to_owned(),
                Some(page_index),
                Some(item_id.0.to_string()),
                None,
            ),
            ComplianceIssueKind::MissingFormulaAltText {
                page_index,
                item_id,
            } => (
                "missingFormulaAltText".to_owned(),
                Some(page_index),
                Some(item_id.0.to_string()),
                None,
            ),
            ComplianceIssueKind::UnsupportedColorSpace { page_index, reason } => (
                "unsupportedColorSpace".to_owned(),
                Some(page_index),
                None,
                Some(reason),
            ),
            _ => ("unknown".to_owned(), None, None, None),
        };

        Self {
            kind,
            message: issue.message,
            page_index,
            item_id,
            reason,
        }
    }
}

/// Optional structured details payload attached to a JS error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmErrorDetails {
    /// Compliance issues reported by the PDF exporter.
    pub issues: Vec<WasmComplianceIssue>,
}

/// Typed error enum returned by [`crate::WasmCore`] and serialized cleanly to JS.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WasmError {
    /// Engine or renderer configuration was invalid.
    #[error("invalid configuration: {message}")]
    InvalidConfig {
        /// Validation failure message.
        message: String,
    },

    /// Method argument was invalid or out of range.
    #[error("invalid argument: {message}")]
    InvalidArgument {
        /// Argument validation failure message.
        message: String,
    },

    /// Operation requires an open document via `open_root`.
    #[error("no root document has been opened")]
    DocumentNotOpened,

    /// Virtual filesystem operation failed.
    #[error("vfs error: {message}")]
    Vfs {
        /// Error detail message.
        message: String,
    },

    /// Compilation, span tracking, scene IR, or spatial indexing failed.
    #[error("compile error: {message}")]
    Compile {
        /// Error detail message.
        message: String,
    },

    /// Incremental PDF generation or compaction failed.
    #[error("pdf error: {message}")]
    Pdf {
        /// Error detail message.
        message: String,
    },

    /// Requested export profile violated PDF/A-4 or PDF/UA-2 compliance rules.
    #[error("{message}")]
    Compliance {
        /// Summary compliance error message.
        message: String,
        /// Structured list of compliance issues.
        issues: Vec<WasmComplianceIssue>,
    },

    /// Rasterization or tile cache operation failed.
    #[error("render error: {message}")]
    Render {
        /// Error detail message.
        message: String,
    },

    /// JavaScript / Rust serialization or deserialization failed.
    #[error("serialization error: {message}")]
    Serialization {
        /// Error detail message.
        message: String,
    },
}

impl WasmError {
    /// Returns the stable machine-readable error code string.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "INVALID_CONFIG",
            Self::InvalidArgument { .. } => "INVALID_ARGUMENT",
            Self::DocumentNotOpened => "DOCUMENT_NOT_OPENED",
            Self::Vfs { .. } => "VFS_ERROR",
            Self::Compile { .. } => "COMPILE_ERROR",
            Self::Pdf { .. } => "PDF_ERROR",
            Self::Compliance { .. } => "COMPLIANCE_ERROR",
            Self::Render { .. } => "RENDER_ERROR",
            Self::Serialization { .. } => "SERIALIZATION_ERROR",
        }
    }

    /// Returns the human-readable error message.
    #[must_use]
    pub fn message(&self) -> String {
        self.to_string()
    }

    /// Returns optional structured error details (for compliance errors).
    #[must_use]
    pub fn details(&self) -> Option<WasmErrorDetails> {
        match self {
            Self::Compliance { issues, .. } => Some(WasmErrorDetails {
                issues: issues.clone(),
            }),
            _ => None,
        }
    }

    /// Converts this error into a JS `Error` object with `{ name, code, message, details? }`.
    #[must_use]
    pub fn to_js_value(&self) -> JsValue {
        let err = JsError::new(&self.message());
        let _ = Reflect::set(
            &err,
            &JsValue::from_str("name"),
            &JsValue::from_str("HotLatexError"),
        );
        let _ = Reflect::set(
            &err,
            &JsValue::from_str("code"),
            &JsValue::from_str(self.code()),
        );
        if let Some(details) = self.details() {
            let serializer = serde_wasm_bindgen::Serializer::json_compatible();
            if let Ok(details_js) = details.serialize(&serializer) {
                let _ = Reflect::set(&err, &JsValue::from_str("details"), &details_js);
            }
        }
        err.into()
    }
}

impl From<PdfError> for WasmError {
    fn from(err: PdfError) -> Self {
        match err {
            PdfError::ComplianceViolation(issues) => {
                let message = PdfError::ComplianceViolation(issues.clone()).to_string();
                let mapped = issues.into_iter().map(WasmComplianceIssue::from).collect();
                Self::Compliance {
                    message,
                    issues: mapped,
                }
            }
            PdfError::InvalidDate { reason } => Self::InvalidArgument { message: reason },
            other => Self::Pdf {
                message: other.to_string(),
            },
        }
    }
}

impl From<RenderError> for WasmError {
    fn from(err: RenderError) -> Self {
        match err {
            RenderError::NoDocumentLoaded => Self::DocumentNotOpened,
            RenderError::InvalidConfig { .. } | RenderError::InvalidTileSize { .. } => {
                Self::InvalidConfig {
                    message: err.to_string(),
                }
            }
            RenderError::InvalidDpi { .. } | RenderError::InvalidClipRect { .. } => {
                Self::InvalidArgument {
                    message: err.to_string(),
                }
            }
            other => Self::Render {
                message: other.to_string(),
            },
        }
    }
}

impl From<SceneError> for WasmError {
    fn from(err: SceneError) -> Self {
        Self::InvalidArgument {
            message: err.to_string(),
        }
    }
}

impl From<EngineError> for WasmError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::DocumentNotOpened => Self::DocumentNotOpened,
            EngineError::InvalidConfig { reason } => Self::InvalidConfig { message: reason },
            EngineError::Vfs(vfs_err) => Self::Vfs {
                message: vfs_err.to_string(),
            },
            EngineError::Pdf(pdf_err) => Self::from(pdf_err),
            other => Self::Compile {
                message: other.to_string(),
            },
        }
    }
}
