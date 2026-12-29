//! PostScript figures for pdfTeX, which reads them as PDF files.
//!
//! LaTeX's `epstopdf` package lets Ghostscript write `figure-eps-converted-to.pdf`. Here that file
//! seems to exist already, and is made when pdfTeX opens it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use hlx_ps::FontSource;

use crate::bundle::TexTree;

const CONVERTED: &str = "-eps-converted-to.pdf";

/// Path of the figure that a file named by `epstopdf` is made of.
pub(crate) fn original_of(path: &str) -> Option<String> {
    Some(format!("{}.eps", path.strip_suffix(CONVERTED)?))
}

/// Path that `epstopdf` gives to the PDF file of a figure.
pub(crate) fn converted_name(path: &str) -> Option<String> {
    Some(format!("{}{CONVERTED}", path.strip_suffix(".eps")?))
}

#[derive(Clone)]
struct Converted {
    source: Arc<[u8]>,
    pdf: Option<Arc<[u8]>>,
    warnings: Vec<String>,
}

/// Converts figures and remembers the last state of each.
#[derive(Default)]
pub(crate) struct Figures {
    fonts: Option<Arc<TexTree>>,
    known: Mutex<HashMap<String, Converted>>,
}

impl std::fmt::Debug for Figures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Figures").finish_non_exhaustive()
    }
}

impl Figures {
    pub(crate) fn new(fonts: Arc<TexTree>) -> Self {
        Self {
            fonts: Some(fonts),
            known: Mutex::default(),
        }
    }

    /// Returns the PDF file for the figure at `path`, or `None` if it is not PostScript.
    pub(crate) fn convert(&self, path: &str, source: Arc<[u8]>) -> Option<Arc<[u8]>> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(figure) = known.get(path).filter(|figure| figure.source == source) {
            return figure.pdf.clone();
        }
        let (pdf, warnings) = match hlx_ps::convert(&source, self) {
            Ok(figure) => (Some(Arc::from(figure.pdf)), figure.warnings),
            Err(error) => (None, vec![error.to_string()]),
        };
        let figure = Converted {
            source,
            pdf: pdf.clone(),
            warnings,
        };
        known.insert(path.to_owned(), figure);
        pdf
    }

    /// What the last state of the figure at `path` lacks.
    pub(crate) fn warnings(&self, path: &str) -> Vec<String> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .get(path)
            .map_or_else(Vec::new, |figure| figure.warnings.clone())
    }
}

impl FontSource for Figures {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        // A tree that cannot be read has other errors than a figure without a font.
        let font = self.fonts.as_ref()?.read_by_name(name).ok()??;
        Some(font.to_vec())
    }
}
