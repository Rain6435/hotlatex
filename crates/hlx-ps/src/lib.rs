//! Turns PostScript figures into PDF files.
//!
//! PostScript is a programming language, so this is an interpreter for it, with the graphics that
//! figures use. Paths, text, images, patterns and shadings stay what they are; nothing is turned into
//! pixels. The interpreter has no access to files, and it stops programs that do not end.
//!
//! ```
//! let source = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 20 10\n0 0 10 10 rectfill\n";
//! let figure = hlx_ps::convert(source, &hlx_ps::NoFonts)?;
//! assert!(figure.pdf.starts_with(b"%PDF"));
//! # Ok::<(), hlx_ps::PsError>(())
//! ```

#![forbid(unsafe_code)]

use std::sync::Arc;

mod budget;
mod charstring;
mod color;
mod font;
mod graphics;
mod image;
mod interpreter;
mod matrix;
mod object;
mod operators;
mod output;
mod page;
mod scan;
mod sfnt;
mod stream;
#[cfg(test)]
mod tests;

pub use page::{Layer, Note, PART_END, Page, run_page};

/// Fonts that figures use without bringing them along.
pub trait FontSource {
    /// Returns the Type 1 font with the file name `name`, such as `uhvr8a.pfb`.
    fn load(&self, name: &str) -> Option<Vec<u8>>;

    /// Returns what a font shows that the program of a page got with `number hlx@font`.
    fn page_glyph(&self, _font: usize, _code: u8) -> Option<PageGlyph> {
        None
    }
}

/// A glyph of an OpenType or TrueType font.
#[derive(Debug, Clone)]
pub struct PageGlyph {
    /// The font file.
    pub font: Arc<[u8]>,
    /// The number of the glyph in it.
    pub glyph: u16,
    /// The text that it stands for.
    pub text: String,
}

/// No fonts. Text in fonts that are not part of the figure is missing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFonts;

impl FontSource for NoFonts {
    fn load(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }
}

/// The page of a figure without a bounding box, as Ghostscript has it by default in TeX Live's
/// `epstopdf`.
const A4: [f64; 4] = [0.0, 0.0, 595.0, 842.0];

/// Why a figure could not be converted at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PsError {
    /// The file does not begin like PostScript.
    #[error("the file is not PostScript")]
    NotPostScript,
}

/// Figure as a PDF file with one page.
#[derive(Debug, Clone)]
pub struct Figure {
    /// The PDF file. Its page has the size of the bounding box.
    pub pdf: Vec<u8>,
    /// Left, bottom, right and top in points, from the `%%BoundingBox` comment.
    pub bounding_box: [f64; 4],
    /// What the page lacks.
    pub warnings: Vec<String>,
}

/// Converts the first page of a PostScript file.
///
/// Errors in the program are warnings, because the figure usually shows most of its content.
///
/// # Errors
///
/// Returns [`PsError`] if the file is not PostScript.
pub fn convert(source: &[u8], fonts: &dyn FontSource) -> Result<Figure, PsError> {
    let program = program_part(source);
    if !program.trim_ascii_start().starts_with(b"%!") && !program.starts_with(b"\x04%!") {
        return Err(PsError::NotPostScript);
    }
    budget::reset();
    let found = bounding_box(program);
    let bounding_box = found.unwrap_or(A4);
    let (pdf, mut warnings) =
        interpreter::Interpreter::new(fonts, bounding_box).run_figure(program);
    if found.is_none() {
        warnings.push("the figure does not say how large it is, so it takes a page".to_owned());
    }
    Ok(Figure {
        pdf,
        bounding_box,
        warnings,
    })
}

/// Returns the program without the preview pictures that some files from Windows have.
#[must_use]
pub fn program_part(source: &[u8]) -> &[u8] {
    if !source.starts_with(b"\xc5\xd0\xd3\xc6") {
        return source;
    }
    let number = |at: usize| {
        let bytes = source.get(at..at + 4)?;
        let bytes = <[u8; 4]>::try_from(bytes).ok()?;
        usize::try_from(u32::from_le_bytes(bytes)).ok()
    };
    let part = number(4).zip(number(8)).and_then(|(start, length)| {
        let end = start.checked_add(length)?.min(source.len());
        source.get(start..end)
    });
    part.unwrap_or(source)
}

/// Reads the `%%BoundingBox` comment, which may be at the end of the file.
#[must_use]
pub fn bounding_box(source: &[u8]) -> Option<[f64; 4]> {
    let source = program_part(source);
    let lines = source.split(|byte| matches!(byte, b'\n' | b'\r'));
    for line in lines {
        let Some(values) = line.strip_prefix(b"%%BoundingBox:") else {
            continue;
        };
        let values = String::from_utf8_lossy(values);
        let numbers: Vec<f64> = values
            .split_ascii_whitespace()
            .map_while(|word| word.parse::<f64>().ok())
            .filter(|number| number.abs() < 1e6)
            .collect();
        // Otherwise it says `(atend)`, and a later one has them.
        if let Some([left, bottom, right, top]) = numbers.first_chunk::<4>()
            && left < right
            && bottom < top
        {
            return Some([*left, *bottom, *right, *top]);
        }
    }
    None
}
