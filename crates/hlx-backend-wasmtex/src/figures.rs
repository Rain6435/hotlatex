//! PostScript, SVG, and gnuplot figure handling for pdfTeX, which reads figures as PDF files.
//!
//! LaTeX's `epstopdf` package lets Ghostscript write `figure-eps-converted-to.pdf`, and the `svg`
//! package lets Inkscape write `svg-inkscape/figure_svg-tex.pdf` (or `figure_svg-raw.pdf`). Here
//! those PDF files seem to exist already, and are made when pdfTeX opens them without starting any
//! external program.
//!
//! Requests for `gnuplot` / `gnuplottex` files cannot run `gnuplot` in this environment and emit
//! an actionable warning explaining how to pre-generate the output locally.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use hlx_ps::FontSource;
use thiserror::Error;

use crate::bundle::TexTree;

const EPS_CONVERTED: &str = "-eps-converted-to.pdf";
const SVG_CONVERTED: &str = "-svg-converted-to.pdf";
const SVG_TEX_CONVERTED: &str = "_svg-tex.pdf";
const SVG_RAW_CONVERTED: &str = "_svg-raw.pdf";
const SVG_INKSCAPE_DIR: &str = "svg-inkscape/";

/// Maximum recursion depth for nested SVG `<g>` elements.
const MAX_SVG_DEPTH: usize = 128;

/// Maximum number of SVG elements processed per file to prevent runaway inputs.
const MAX_SVG_ELEMENTS: usize = 100_000;

/// Maximum SVG source size accepted by the built-in converter (16 MiB).
const MAX_SVG_BYTES: usize = 16 << 20;

/// Path of the figure that a converted PDF file is made of.
pub(crate) fn original_of(path: &str) -> Option<String> {
    if let Some(stem) = path.strip_suffix(EPS_CONVERTED) {
        return Some(format!("{stem}.eps"));
    }
    if let Some(stem) = path.strip_suffix(SVG_CONVERTED) {
        return Some(format!("{stem}.svg"));
    }
    if let Some(stem) = path
        .strip_suffix(SVG_TEX_CONVERTED)
        .or_else(|| path.strip_suffix(SVG_RAW_CONVERTED))
    {
        let normalized = strip_svg_inkscape_dir(stem);
        return Some(format!("{normalized}.svg"));
    }
    None
}

fn strip_svg_inkscape_dir(stem: &str) -> String {
    if let Some(rest) = stem.strip_prefix(SVG_INKSCAPE_DIR) {
        return rest.to_owned();
    }
    if let Some(pos) = stem.rfind(&format!("/{SVG_INKSCAPE_DIR}")) {
        let prefix = &stem[..=pos];
        let rest = &stem[pos + 1 + SVG_INKSCAPE_DIR.len()..];
        return format!("{prefix}{rest}");
    }
    stem.to_owned()
}

/// Path that conversion packages give to the PDF file of a figure.
pub(crate) fn converted_name(path: &str) -> Option<String> {
    if let Some(stem) = path.strip_suffix(".eps") {
        return Some(format!("{stem}{EPS_CONVERTED}"));
    }
    if let Some(stem) = path.strip_suffix(".svg") {
        return Some(format!("{stem}{SVG_CONVERTED}"));
    }
    None
}

/// Whether `path` looks like a gnuplot script or plot request.
pub(crate) fn is_gnuplot_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".gnuplot") || lower.ends_with(".gp") || lower.ends_with(".plt")
}

/// Returns an actionable warning explaining how to pre-generate a gnuplot plot locally.
pub(crate) fn gnuplot_warning(path: &str) -> String {
    format!(
        "gnuplot cannot be run for `{path}` because external programs are disabled. \
         Run `gnuplot {path}` locally to generate the `.table`, `.pdf`, or `.tex` output \
         and include that file in your project"
    )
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

    /// Returns the PDF file for the figure at `path`, or `None` if it cannot be converted.
    pub(crate) fn convert(&self, path: &str, source: Arc<[u8]>) -> Option<Arc<[u8]>> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(figure) = known.get(path).filter(|figure| figure.source == source) {
            return figure.pdf.clone();
        }
        let (pdf, warnings) = if is_svg_file(path) {
            match convert_svg(&source) {
                Ok(figure) => (Some(Arc::from(figure.pdf)), figure.warnings),
                Err(error) => (None, vec![error.to_string()]),
            }
        } else if is_gnuplot_file(path) {
            (None, vec![gnuplot_warning(path)])
        } else {
            match hlx_ps::convert(&source, self) {
                Ok(figure) => (Some(Arc::from(figure.pdf)), figure.warnings),
                Err(error) => (None, vec![error.to_string()]),
            }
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
        if let Some(figure) = known.get(path) {
            return figure.warnings.clone();
        }
        if is_gnuplot_file(path) {
            return vec![gnuplot_warning(path)];
        }
        Vec::new()
    }
}

impl FontSource for Figures {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        // A tree that cannot be read has other errors than a figure without a font.
        let font = self.fonts.as_ref()?.read_by_name(name).ok()??;
        Some(font.to_vec())
    }
}

fn is_svg_file(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".svg")
}

// ---------------------------------------------------------------------------
// Pure-Rust lightweight SVG -> PDF vector converter
// ---------------------------------------------------------------------------

/// Output of converting an SVG document into a single-page PDF figure.
#[derive(Debug, Clone)]
pub(crate) struct SvgPdf {
    pub(crate) pdf: Vec<u8>,
    pub(crate) warnings: Vec<String>,
}

/// Errors returned by the built-in SVG-to-PDF converter.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub(crate) enum SvgError {
    #[error("SVG input exceeds the maximum supported size of {limit} bytes")]
    TooLarge { limit: usize },
    #[error("SVG input is not valid UTF-8: {0}")]
    InvalidUtf8(String),
    #[error("malformed SVG XML: {0}")]
    MalformedXml(String),
    #[error("SVG document is missing an <svg> root element")]
    MissingRoot,
    #[error("SVG nesting depth exceeds {limit}")]
    TooDeep { limit: usize },
    #[error("SVG element count exceeds {limit}")]
    TooManyElements { limit: usize },
    #[error("SVG has invalid dimensions")]
    InvalidDimensions,
}

/// Converts an SVG byte slice into a deterministic, single-page PDF 1.7 vector figure.
pub(crate) fn convert_svg(source: &[u8]) -> Result<SvgPdf, SvgError> {
    if source.len() > MAX_SVG_BYTES {
        return Err(SvgError::TooLarge {
            limit: MAX_SVG_BYTES,
        });
    }
    let text = std::str::from_utf8(source).map_err(|e| SvgError::InvalidUtf8(e.to_string()))?;
    let mut parser = XmlParser::new(text);
    let mut elements = 0usize;
    let mut warnings = BTreeSet::new();

    // Find the root <svg> element.
    let (svg_attrs, svg_self_closing) = loop {
        match parser.next_event()? {
            Some(XmlEvent::Start {
                name,
                attrs,
                self_closing,
            }) if local_name(&name) == "svg" => break (attrs, self_closing),
            Some(XmlEvent::Start { .. } | XmlEvent::End { .. } | XmlEvent::Text) => {}
            None => return Err(SvgError::MissingRoot),
        }
    };

    let (page_w, page_h, vb_x, vb_y, vb_w, vb_h) = parse_svg_dimensions(&svg_attrs)?;
    let mut emitter = PdfEmitter::new(page_w, page_h);

    // Map SVG coordinates (origin top-left, Y down) to PDF coordinates (origin bottom-left, Y up).
    let sx = page_w / vb_w;
    let sy = -page_h / vb_h;
    let tx = -vb_x * sx;
    let ty = page_h - vb_y * sy;
    emitter.push_state();
    emitter.concat_matrix(Transform {
        a: sx,
        b: 0.0,
        c: 0.0,
        d: sy,
        e: tx,
        f: ty,
    });

    if !svg_self_closing {
        let mut stack: Vec<StyleState> = vec![StyleState::default().with_attrs(&svg_attrs)];
        let mut skip_depth: usize = 0;

        while let Some(event) = parser.next_event()? {
            match event {
                XmlEvent::Start {
                    name,
                    attrs,
                    self_closing,
                } => {
                    elements += 1;
                    if elements > MAX_SVG_ELEMENTS {
                        return Err(SvgError::TooManyElements {
                            limit: MAX_SVG_ELEMENTS,
                        });
                    }
                    let tag = local_name(&name);
                    if skip_depth > 0 {
                        if !self_closing {
                            skip_depth += 1;
                        }
                        continue;
                    }
                    if matches!(
                        tag,
                        "defs"
                            | "style"
                            | "title"
                            | "desc"
                            | "metadata"
                            | "linearGradient"
                            | "radialGradient"
                            | "pattern"
                            | "clipPath"
                            | "mask"
                            | "filter"
                            | "symbol"
                    ) {
                        if matches!(
                            tag,
                            "linearGradient"
                                | "radialGradient"
                                | "pattern"
                                | "clipPath"
                                | "mask"
                                | "filter"
                        ) {
                            warnings.insert(format!("SVG <{tag}> is not supported yet"));
                        }
                        if !self_closing {
                            skip_depth = 1;
                        }
                        continue;
                    }

                    let parent_style = stack.last().cloned().unwrap_or_default();
                    let style = parent_style.with_attrs(&attrs);
                    let transform = attr_value(&attrs, "transform").and_then(parse_transform);

                    match tag {
                        "g" | "svg" | "a" => {
                            if !self_closing {
                                if stack.len() >= MAX_SVG_DEPTH {
                                    return Err(SvgError::TooDeep {
                                        limit: MAX_SVG_DEPTH,
                                    });
                                }
                                emitter.push_state();
                                if let Some(m) = transform {
                                    emitter.concat_matrix(m);
                                }
                                stack.push(style);
                            }
                        }
                        "rect" => draw_rect(&mut emitter, &attrs, &style, transform),
                        "circle" => draw_circle(&mut emitter, &attrs, &style, transform),
                        "ellipse" => draw_ellipse(&mut emitter, &attrs, &style, transform),
                        "line" => draw_line(&mut emitter, &attrs, &style, transform),
                        "polyline" => draw_poly(&mut emitter, &attrs, &style, transform, false),
                        "polygon" => draw_poly(&mut emitter, &attrs, &style, transform, true),
                        "path" => draw_path(&mut emitter, &attrs, &style, transform, &mut warnings),
                        "text" | "image" | "use" => {
                            warnings.insert(format!("SVG <{tag}> is not supported yet"));
                            if !self_closing {
                                skip_depth = 1;
                            }
                        }
                        _ => {
                            if !self_closing {
                                if stack.len() >= MAX_SVG_DEPTH {
                                    return Err(SvgError::TooDeep {
                                        limit: MAX_SVG_DEPTH,
                                    });
                                }
                                emitter.push_state();
                                if let Some(m) = transform {
                                    emitter.concat_matrix(m);
                                }
                                stack.push(style);
                            }
                        }
                    }
                }
                XmlEvent::End { name } => {
                    if skip_depth > 0 {
                        skip_depth -= 1;
                        continue;
                    }
                    let tag = local_name(&name);
                    if tag == "svg" && stack.len() == 1 {
                        break;
                    }
                    if stack.len() > 1 {
                        stack.pop();
                        emitter.pop_state();
                    }
                }
                XmlEvent::Text => {}
            }
        }
    }

    emitter.pop_state();
    Ok(SvgPdf {
        pdf: emitter.finish(),
        warnings: warnings.into_iter().collect(),
    })
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn attr_value<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn parse_svg_dimensions(
    attrs: &[(String, String)],
) -> Result<(f64, f64, f64, f64, f64, f64), SvgError> {
    let view_box = attr_value(attrs, "viewBox").and_then(parse_view_box);
    let width = attr_value(attrs, "width").and_then(parse_length_pt);
    let height = attr_value(attrs, "height").and_then(parse_length_pt);

    let (page_w, page_h, vb_x, vb_y, vb_w, vb_h) = match (view_box, width, height) {
        (Some((x, y, vw, vh)), Some(w), Some(h)) => (w, h, x, y, vw, vh),
        (Some((x, y, vw, vh)), Some(w), None) => (w, w * (vh / vw), x, y, vw, vh),
        (Some((x, y, vw, vh)), None, Some(h)) => (h * (vw / vh), h, x, y, vw, vh),
        (Some((x, y, vw, vh)), None, None) => (vw, vh, x, y, vw, vh),
        (None, Some(w), Some(h)) => (w, h, 0.0, 0.0, w, h),
        (None, Some(w), None) => (w, w, 0.0, 0.0, w, w),
        (None, None, Some(h)) => (h, h, 0.0, 0.0, h, h),
        (None, None, None) => (300.0, 150.0, 0.0, 0.0, 300.0, 150.0),
    };

    if !page_w.is_finite()
        || !page_h.is_finite()
        || !vb_w.is_finite()
        || !vb_h.is_finite()
        || page_w <= 0.0
        || page_h <= 0.0
        || vb_w <= 0.0
        || vb_h <= 0.0
    {
        return Err(SvgError::InvalidDimensions);
    }

    Ok((page_w, page_h, vb_x, vb_y, vb_w, vb_h))
}

fn parse_view_box(s: &str) -> Option<(f64, f64, f64, f64)> {
    let mut nums = NumberParser::new(s);
    let x = nums.next_number()?;
    let y = nums.next_number()?;
    let w = nums.next_number()?;
    let h = nums.next_number()?;
    Some((x, y, w, h))
}

fn parse_length_pt(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let split = s
        .find(|c: char| {
            !c.is_ascii_digit() && c != '.' && c != '-' && c != '+' && c != 'e' && c != 'E'
        })
        .unwrap_or(s.len());
    let num: f64 = s[..split].parse().ok()?;
    let unit = s[split..].trim().to_ascii_lowercase();
    let factor = match unit.as_str() {
        "" | "px" => 0.75,
        "pt" => 1.0,
        "pc" => 12.0,
        "in" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        "em" | "rem" => 12.0,
        _ => return None,
    };
    let val = num * factor;
    val.is_finite().then_some(val)
}

fn parse_f64_attr(attrs: &[(String, String)], key: &str) -> Option<f64> {
    let raw = attr_value(attrs, key)?.trim();
    let val = raw.parse::<f64>().ok().or_else(|| parse_length_pt(raw))?;
    val.is_finite().then_some(val)
}

// ---------------------------------------------------------------------------
// Minimal XML tokenizer
// ---------------------------------------------------------------------------

enum XmlEvent {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End {
        name: String,
    },
    Text,
}

struct XmlParser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn next_event(&mut self) -> Result<Option<XmlEvent>, SvgError> {
        while !self.rest().is_empty() {
            if self.rest().starts_with('<') {
                if self.rest().starts_with("<!--") {
                    let end = self
                        .rest()
                        .find("-->")
                        .ok_or_else(|| SvgError::MalformedXml("unterminated comment".into()))?;
                    self.pos += end + 3;
                    continue;
                }
                if self.rest().starts_with("<?") {
                    let end = self.rest().find("?>").ok_or_else(|| {
                        SvgError::MalformedXml("unterminated processing instruction".into())
                    })?;
                    self.pos += end + 2;
                    continue;
                }
                if self.rest().starts_with("<![CDATA[") {
                    let end = self
                        .rest()
                        .find("]]>")
                        .ok_or_else(|| SvgError::MalformedXml("unterminated CDATA".into()))?;
                    self.pos += end + 3;
                    return Ok(Some(XmlEvent::Text));
                }
                if self.rest().starts_with("<!") {
                    self.skip_doctype()?;
                    continue;
                }
                if self.rest().starts_with("</") {
                    self.pos += 2;
                    self.skip_ws();
                    let name = self.read_name()?;
                    self.skip_ws();
                    if !self.rest().starts_with('>') {
                        return Err(SvgError::MalformedXml(format!(
                            "expected '>' in closing tag </{name}>"
                        )));
                    }
                    self.pos += 1;
                    return Ok(Some(XmlEvent::End { name }));
                }
                return self.read_start_tag().map(Some);
            }
            let next_lt = self.rest().find('<').unwrap_or(self.rest().len());
            let text = &self.rest()[..next_lt];
            self.pos += next_lt;
            if !text.trim().is_empty() {
                return Ok(Some(XmlEvent::Text));
            }
        }
        Ok(None)
    }

    fn skip_doctype(&mut self) -> Result<(), SvgError> {
        let mut depth = 0usize;
        let bytes = self.rest().as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'<' => depth += 1,
                b'>' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        self.pos += i + 1;
                        return Ok(());
                    }
                }
                _ => {}
            }
            i += 1;
        }
        Err(SvgError::MalformedXml(
            "unterminated <!...> declaration".into(),
        ))
    }

    fn read_start_tag(&mut self) -> Result<XmlEvent, SvgError> {
        self.pos += 1; // skip '<'
        let name = self.read_name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Ok(XmlEvent::Start {
                    name,
                    attrs,
                    self_closing: true,
                });
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                return Ok(XmlEvent::Start {
                    name,
                    attrs,
                    self_closing: false,
                });
            }
            if self.rest().is_empty() {
                return Err(SvgError::MalformedXml(format!(
                    "unterminated start tag <{name}>"
                )));
            }
            let key = self.read_name()?;
            self.skip_ws();
            if !self.rest().starts_with('=') {
                attrs.push((key, String::new()));
                continue;
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.read_attr_value()?;
            attrs.push((key, unescape_xml(&value)));
        }
    }

    fn read_name(&mut self) -> Result<String, SvgError> {
        let end = self
            .rest()
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/' | '<'))
            .unwrap_or(self.rest().len());
        if end == 0 {
            return Err(SvgError::MalformedXml(
                "expected XML tag or attribute name".into(),
            ));
        }
        let name = self.rest()[..end].to_owned();
        self.pos += end;
        Ok(name)
    }

    fn read_attr_value(&mut self) -> Result<String, SvgError> {
        let Some(quote) = self.rest().chars().next() else {
            return Err(SvgError::MalformedXml("missing attribute value".into()));
        };
        if quote == '"' || quote == '\'' {
            self.pos += 1;
            let end = self
                .rest()
                .find(quote)
                .ok_or_else(|| SvgError::MalformedXml("unterminated attribute value".into()))?;
            let val = self.rest()[..end].to_owned();
            self.pos += end + 1;
            Ok(val)
        } else {
            let end = self
                .rest()
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .unwrap_or(self.rest().len());
            let val = self.rest()[..end].to_owned();
            self.pos += end;
            Ok(val)
        }
    }

    fn skip_ws(&mut self) {
        let trimmed = self
            .rest()
            .trim_start_matches(|c: char| c.is_ascii_whitespace());
        self.pos = self.input.len() - trimmed.len();
    }
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Colors, styles, and transforms
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgb {
    r: f64,
    g: f64,
    b: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct StyleState {
    fill: Option<Rgb>,
    fill_opacity: f64,
    fill_even_odd: bool,
    stroke: Option<Rgb>,
    stroke_opacity: f64,
    stroke_width: f64,
    stroke_linecap: u8,
    stroke_linejoin: u8,
    stroke_miterlimit: f64,
    opacity: f64,
}

impl Default for StyleState {
    fn default() -> Self {
        Self {
            fill: Some(Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            }),
            fill_opacity: 1.0,
            fill_even_odd: false,
            stroke: None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            stroke_linecap: 0,
            stroke_linejoin: 0,
            stroke_miterlimit: 4.0,
            opacity: 1.0,
        }
    }
}

impl StyleState {
    fn with_attrs(&self, attrs: &[(String, String)]) -> Self {
        let mut next = self.clone();
        for (k, v) in attrs {
            next.apply_prop(k, v);
        }
        if let Some(inline) = attr_value(attrs, "style") {
            for decl in inline.split(';') {
                if let Some((k, v)) = decl.split_once(':') {
                    next.apply_prop(k.trim(), v.trim());
                }
            }
        }
        next
    }

    fn apply_prop(&mut self, key: &str, value: &str) {
        let v = value.trim();
        match key {
            "fill" => {
                if let Some(color) = parse_paint(v) {
                    self.fill = color;
                }
            }
            "stroke" => {
                if let Some(color) = parse_paint(v) {
                    self.stroke = color;
                }
            }
            "fill-opacity" => {
                if let Ok(a) = v.parse::<f64>()
                    && a.is_finite()
                {
                    self.fill_opacity = a.clamp(0.0, 1.0);
                }
            }
            "stroke-opacity" => {
                if let Ok(a) = v.parse::<f64>()
                    && a.is_finite()
                {
                    self.stroke_opacity = a.clamp(0.0, 1.0);
                }
            }
            "opacity" => {
                if let Ok(a) = v.parse::<f64>()
                    && a.is_finite()
                {
                    self.opacity = (self.opacity * a.clamp(0.0, 1.0)).clamp(0.0, 1.0);
                }
            }
            "stroke-width" => {
                if let Some(w) = v.parse::<f64>().ok().or_else(|| parse_length_pt(v))
                    && w.is_finite()
                    && w >= 0.0
                {
                    self.stroke_width = w;
                }
            }
            "stroke-linecap" => {
                self.stroke_linecap = match v {
                    "round" => 1,
                    "square" => 2,
                    _ => 0,
                };
            }
            "stroke-linejoin" => {
                self.stroke_linejoin = match v {
                    "round" => 1,
                    "bevel" => 2,
                    _ => 0,
                };
            }
            "stroke-miterlimit" => {
                if let Ok(m) = v.parse::<f64>()
                    && m.is_finite()
                    && m >= 1.0
                {
                    self.stroke_miterlimit = m;
                }
            }
            "fill-rule" => {
                self.fill_even_odd = v == "evenodd";
            }
            _ => {}
        }
    }
}

/// Returns `Some(None)` for `none`/`transparent`, `Some(Some(rgb))` for a valid color, or `None`
/// if the value could not be parsed.
fn parse_paint(raw: &str) -> Option<Option<Rgb>> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "none" || s == "transparent" {
        return Some(None);
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex).map(Some);
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() == 3 {
            let parse_chan = |p: &str| -> Option<f64> {
                if let Some(pct) = p.strip_suffix('%') {
                    pct.parse::<f64>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0))
                } else {
                    p.parse::<f64>().ok().map(|v| (v / 255.0).clamp(0.0, 1.0))
                }
            };
            return Some(Some(Rgb {
                r: parse_chan(parts[0])?,
                g: parse_chan(parts[1])?,
                b: parse_chan(parts[2])?,
            }));
        }
        return None;
    }
    named_color(&s).map(Some)
}

fn parse_hex_color(hex: &str) -> Option<Rgb> {
    let bytes = hex.as_bytes();
    let hex_digit = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(10 + b - b'a'),
            b'A'..=b'F' => Some(10 + b - b'A'),
            _ => None,
        }
    };
    match bytes.len() {
        3 | 4 => {
            let r = hex_digit(bytes[0])? * 17;
            let g = hex_digit(bytes[1])? * 17;
            let b = hex_digit(bytes[2])? * 17;
            Some(Rgb {
                r: f64::from(r) / 255.0,
                g: f64::from(g) / 255.0,
                b: f64::from(b) / 255.0,
            })
        }
        6 | 8 => {
            let r = hex_digit(bytes[0])? * 16 + hex_digit(bytes[1])?;
            let g = hex_digit(bytes[2])? * 16 + hex_digit(bytes[3])?;
            let b = hex_digit(bytes[4])? * 16 + hex_digit(bytes[5])?;
            Some(Rgb {
                r: f64::from(r) / 255.0,
                g: f64::from(g) / 255.0,
                b: f64::from(b) / 255.0,
            })
        }
        _ => None,
    }
}

fn named_color(name: &str) -> Option<Rgb> {
    let (r, g, b) = match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "gray" | "grey" => (128, 128, 128),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "silver" => (192, 192, 192),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "lime" => (0, 255, 0),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "purple" => (128, 0, 128),
        "orange" => (255, 165, 0),
        "brown" => (165, 42, 42),
        "pink" => (255, 192, 203),
        "gold" => (255, 215, 0),
        "steelblue" => (70, 130, 180),
        "crimson" => (220, 20, 60),
        "indigo" => (75, 0, 130),
        "violet" => (238, 130, 238),
        "coral" => (255, 127, 80),
        "salmon" => (250, 128, 114),
        "darkgreen" => (0, 100, 0),
        "darkblue" => (0, 0, 139),
        "darkred" => (139, 0, 0),
        _ => return None,
    };
    Some(Rgb {
        r: f64::from(r) / 255.0,
        g: f64::from(g) / 255.0,
        b: f64::from(b) / 255.0,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Transform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Transform {
    const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Multiplies `self * rhs` using SVG/PDF column-vector convention.
    fn then(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }
}

fn parse_transform(s: &str) -> Option<Transform> {
    let mut acc = Transform::identity();
    let mut rest = s.trim();
    let mut found = false;
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let close = rest[open + 1..].find(')')?;
        let name = rest[..open].trim();
        let args_str = &rest[open + 1..open + 1 + close];
        let mut nums = NumberParser::new(args_str);
        let m = match name {
            "matrix" => Transform {
                a: nums.next_number()?,
                b: nums.next_number()?,
                c: nums.next_number()?,
                d: nums.next_number()?,
                e: nums.next_number()?,
                f: nums.next_number()?,
            },
            "translate" => {
                let tx = nums.next_number()?;
                let ty = nums.next_number().unwrap_or(0.0);
                Transform {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: tx,
                    f: ty,
                }
            }
            "scale" => {
                let sx = nums.next_number()?;
                let sy = nums.next_number().unwrap_or(sx);
                Transform {
                    a: sx,
                    b: 0.0,
                    c: 0.0,
                    d: sy,
                    e: 0.0,
                    f: 0.0,
                }
            }
            "rotate" => {
                let angle = nums.next_number()?.to_radians();
                let (sin, cos) = angle.sin_cos();
                let rot = Transform {
                    a: cos,
                    b: sin,
                    c: -sin,
                    d: cos,
                    e: 0.0,
                    f: 0.0,
                };
                if let (Some(cx), Some(cy)) = (nums.next_number(), nums.next_number()) {
                    let t1 = Transform {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: cx,
                        f: cy,
                    };
                    let t2 = Transform {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: -cx,
                        f: -cy,
                    };
                    t1.then(rot).then(t2)
                } else {
                    rot
                }
            }
            "skewX" => {
                let tan = nums.next_number()?.to_radians().tan();
                Transform {
                    a: 1.0,
                    b: 0.0,
                    c: tan,
                    d: 1.0,
                    e: 0.0,
                    f: 0.0,
                }
            }
            "skewY" => {
                let tan = nums.next_number()?.to_radians().tan();
                Transform {
                    a: 1.0,
                    b: tan,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: 0.0,
                }
            }
            _ => return None,
        };
        acc = acc.then(m);
        found = true;
        rest = rest[open + 1 + close + 1..]
            .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
    }
    found.then_some(acc)
}

// ---------------------------------------------------------------------------
// Shape & path emitters
// ---------------------------------------------------------------------------

/// Cubic Bézier control point ratio for approximating a quarter circle.
const KAPPA: f64 = 0.552_284_749_830_793_6;

fn with_shape_style(
    emitter: &mut PdfEmitter,
    style: &StyleState,
    transform: Option<Transform>,
    draw: impl FnOnce(&mut PdfEmitter),
) {
    if style.fill.is_none() && style.stroke.is_none() {
        return;
    }
    emitter.push_state();
    if let Some(m) = transform {
        emitter.concat_matrix(m);
    }
    emitter.apply_style(style);
    draw(emitter);
    emitter.paint(style);
    emitter.pop_state();
}

fn draw_rect(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
) {
    let x = parse_f64_attr(attrs, "x").unwrap_or(0.0);
    let y = parse_f64_attr(attrs, "y").unwrap_or(0.0);
    let w = parse_f64_attr(attrs, "width").unwrap_or(0.0);
    let h = parse_f64_attr(attrs, "height").unwrap_or(0.0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let mut rx = parse_f64_attr(attrs, "rx").unwrap_or(0.0).max(0.0);
    let mut ry = parse_f64_attr(attrs, "ry").unwrap_or(0.0).max(0.0);
    if rx == 0.0 && ry > 0.0 {
        rx = ry;
    } else if ry == 0.0 && rx > 0.0 {
        ry = rx;
    }
    rx = rx.min(w / 2.0);
    ry = ry.min(h / 2.0);

    with_shape_style(emitter, style, transform, |e| {
        if rx == 0.0 && ry == 0.0 {
            e.rect(x, y, w, h);
        } else {
            let kx = rx * KAPPA;
            let ky = ry * KAPPA;
            e.move_to(x + rx, y);
            e.line_to(x + w - rx, y);
            e.curve_to(x + w - rx + kx, y, x + w, y + ry - ky, x + w, y + ry);
            e.line_to(x + w, y + h - ry);
            e.curve_to(
                x + w,
                y + h - ry + ky,
                x + w - rx + kx,
                y + h,
                x + w - rx,
                y + h,
            );
            e.line_to(x + rx, y + h);
            e.curve_to(x + rx - kx, y + h, x, y + h - ry + ky, x, y + h - ry);
            e.line_to(x, y + ry);
            e.curve_to(x, y + ry - ky, x + rx - kx, y, x + rx, y);
            e.close_path();
        }
    });
}

fn draw_circle(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
) {
    let cx = parse_f64_attr(attrs, "cx").unwrap_or(0.0);
    let cy = parse_f64_attr(attrs, "cy").unwrap_or(0.0);
    let r = parse_f64_attr(attrs, "r").unwrap_or(0.0);
    if r <= 0.0 {
        return;
    }
    emit_ellipse(emitter, cx, cy, r, r, style, transform);
}

fn draw_ellipse(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
) {
    let cx = parse_f64_attr(attrs, "cx").unwrap_or(0.0);
    let cy = parse_f64_attr(attrs, "cy").unwrap_or(0.0);
    let rx = parse_f64_attr(attrs, "rx").unwrap_or(0.0);
    let ry = parse_f64_attr(attrs, "ry").unwrap_or(0.0);
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    emit_ellipse(emitter, cx, cy, rx, ry, style, transform);
}

fn emit_ellipse(
    emitter: &mut PdfEmitter,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    style: &StyleState,
    transform: Option<Transform>,
) {
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    with_shape_style(emitter, style, transform, |e| {
        e.move_to(cx + rx, cy);
        e.curve_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
        e.curve_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
        e.curve_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
        e.curve_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
        e.close_path();
    });
}

fn draw_line(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
) {
    if style.stroke.is_none() {
        return;
    }
    let x1 = parse_f64_attr(attrs, "x1").unwrap_or(0.0);
    let y1 = parse_f64_attr(attrs, "y1").unwrap_or(0.0);
    let x2 = parse_f64_attr(attrs, "x2").unwrap_or(0.0);
    let y2 = parse_f64_attr(attrs, "y2").unwrap_or(0.0);
    let mut line_style = style.clone();
    line_style.fill = None;
    with_shape_style(emitter, &line_style, transform, |e| {
        e.move_to(x1, y1);
        e.line_to(x2, y2);
    });
}

fn draw_poly(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
    closed: bool,
) {
    let Some(points_str) = attr_value(attrs, "points") else {
        return;
    };
    let mut nums = NumberParser::new(points_str);
    let Some(first_x) = nums.next_number() else {
        return;
    };
    let Some(first_y) = nums.next_number() else {
        return;
    };
    let mut pts = vec![(first_x, first_y)];
    while let (Some(x), Some(y)) = (nums.next_number(), nums.next_number()) {
        pts.push((x, y));
    }
    with_shape_style(emitter, style, transform, |e| {
        e.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            e.line_to(x, y);
        }
        if closed {
            e.close_path();
        }
    });
}

fn draw_path(
    emitter: &mut PdfEmitter,
    attrs: &[(String, String)],
    style: &StyleState,
    transform: Option<Transform>,
    warnings: &mut BTreeSet<String>,
) {
    let Some(d) = attr_value(attrs, "d") else {
        return;
    };
    let mut has_segment = false;
    with_shape_style(emitter, style, transform, |e| {
        let mut p = PathParser::new(d);
        let mut cmd: Option<char> = None;
        let mut cur = (0.0_f64, 0.0_f64);
        let mut start = (0.0_f64, 0.0_f64);
        let mut last_ctrl: Option<(f64, f64)> = None;
        let mut last_cmd = ' ';

        loop {
            p.skip_sep();
            if p.is_empty() {
                break;
            }
            if let Some(ch) = p.peek_cmd() {
                p.pos += 1;
                cmd = Some(ch);
            }
            let Some(c) = cmd else {
                break;
            };
            match c {
                'M' | 'm' => {
                    let Some((x, y)) = p.next_pair() else { break };
                    let (nx, ny) = if c == 'm' {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
                    e.move_to(nx, ny);
                    cur = (nx, ny);
                    start = cur;
                    last_ctrl = None;
                    last_cmd = c;
                    has_segment = true;
                    // Subsequent coordinate pairs after M/m are implicit L/l.
                    cmd = Some(if c == 'm' { 'l' } else { 'L' });
                }
                'L' | 'l' => {
                    let Some((x, y)) = p.next_pair() else { break };
                    let (nx, ny) = if c == 'l' {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
                    e.line_to(nx, ny);
                    cur = (nx, ny);
                    last_ctrl = None;
                    last_cmd = c;
                    has_segment = true;
                }
                'H' | 'h' => {
                    let Some(x) = p.next_number() else { break };
                    let nx = if c == 'h' { cur.0 + x } else { x };
                    e.line_to(nx, cur.1);
                    cur.0 = nx;
                    last_ctrl = None;
                    last_cmd = c;
                    has_segment = true;
                }
                'V' | 'v' => {
                    let Some(y) = p.next_number() else { break };
                    let ny = if c == 'v' { cur.1 + y } else { y };
                    e.line_to(cur.0, ny);
                    cur.1 = ny;
                    last_ctrl = None;
                    last_cmd = c;
                    has_segment = true;
                }
                'C' | 'c' => {
                    let Some((x1, y1)) = p.next_pair() else { break };
                    let Some((x2, y2)) = p.next_pair() else { break };
                    let Some((x, y)) = p.next_pair() else { break };
                    let (c1, c2, end) = if c == 'c' {
                        (
                            (cur.0 + x1, cur.1 + y1),
                            (cur.0 + x2, cur.1 + y2),
                            (cur.0 + x, cur.1 + y),
                        )
                    } else {
                        ((x1, y1), (x2, y2), (x, y))
                    };
                    e.curve_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                    cur = end;
                    last_ctrl = Some(c2);
                    last_cmd = c;
                    has_segment = true;
                }
                'S' | 's' => {
                    let Some((x2, y2)) = p.next_pair() else { break };
                    let Some((x, y)) = p.next_pair() else { break };
                    let c1 = match (last_cmd, last_ctrl) {
                        ('C' | 'c' | 'S' | 's', Some(prev)) => {
                            (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1)
                        }
                        _ => cur,
                    };
                    let (c2, end) = if c == 's' {
                        ((cur.0 + x2, cur.1 + y2), (cur.0 + x, cur.1 + y))
                    } else {
                        ((x2, y2), (x, y))
                    };
                    e.curve_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                    cur = end;
                    last_ctrl = Some(c2);
                    last_cmd = c;
                    has_segment = true;
                }
                'Q' | 'q' => {
                    let Some((qx, qy)) = p.next_pair() else { break };
                    let Some((x, y)) = p.next_pair() else { break };
                    let (ctrl, end) = if c == 'q' {
                        ((cur.0 + qx, cur.1 + qy), (cur.0 + x, cur.1 + y))
                    } else {
                        ((qx, qy), (x, y))
                    };
                    // Elevate quadratic Bézier to cubic Bézier.
                    let c1 = (
                        cur.0 + (2.0 / 3.0) * (ctrl.0 - cur.0),
                        cur.1 + (2.0 / 3.0) * (ctrl.1 - cur.1),
                    );
                    let c2 = (
                        end.0 + (2.0 / 3.0) * (ctrl.0 - end.0),
                        end.1 + (2.0 / 3.0) * (ctrl.1 - end.1),
                    );
                    e.curve_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                    cur = end;
                    last_ctrl = Some(ctrl);
                    last_cmd = c;
                    has_segment = true;
                }
                'T' | 't' => {
                    let Some((x, y)) = p.next_pair() else { break };
                    let ctrl = match (last_cmd, last_ctrl) {
                        ('Q' | 'q' | 'T' | 't', Some(prev)) => {
                            (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1)
                        }
                        _ => cur,
                    };
                    let end = if c == 't' {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
                    let c1 = (
                        cur.0 + (2.0 / 3.0) * (ctrl.0 - cur.0),
                        cur.1 + (2.0 / 3.0) * (ctrl.1 - cur.1),
                    );
                    let c2 = (
                        end.0 + (2.0 / 3.0) * (ctrl.0 - end.0),
                        end.1 + (2.0 / 3.0) * (ctrl.1 - end.1),
                    );
                    e.curve_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                    cur = end;
                    last_ctrl = Some(ctrl);
                    last_cmd = c;
                    has_segment = true;
                }
                'A' | 'a' => {
                    // Consume the 7 arc parameters and connect with a straight line fallback.
                    let (Some(_), Some(_), Some(_), Some(_), Some(_), Some(x), Some(y)) = (
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_flag(),
                        p.next_flag(),
                        p.next_number(),
                        p.next_number(),
                    ) else {
                        break;
                    };
                    warnings.insert(
                        "SVG elliptical arc path commands (A/a) are approximated with straight lines"
                            .into(),
                    );
                    let end = if c == 'a' {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
                    e.line_to(end.0, end.1);
                    cur = end;
                    last_ctrl = None;
                    last_cmd = c;
                    has_segment = true;
                }
                'Z' | 'z' => {
                    e.close_path();
                    cur = start;
                    last_ctrl = None;
                    last_cmd = c;
                    cmd = None;
                }
                _ => break,
            }
        }
        if !has_segment {
            e.no_op();
        }
    });
}

// ---------------------------------------------------------------------------
// Number & path data parsers
// ---------------------------------------------------------------------------

struct NumberParser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> NumberParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn skip_sep(&mut self) {
        let rest = &self.input[self.pos..];
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        self.pos = self.input.len() - trimmed.len();
    }

    fn next_number(&mut self) -> Option<f64> {
        self.skip_sep();
        let rest = &self.input[self.pos..];
        let bytes = rest.as_bytes();
        let mut i = 0;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut saw_digit = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                saw_digit = true;
                i += 1;
            }
        }
        if !saw_digit {
            return None;
        }
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            let exp_start = i;
            i += 1;
            if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let mut saw_exp_digit = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                saw_exp_digit = true;
                i += 1;
            }
            if !saw_exp_digit {
                i = exp_start;
            }
        }
        let val: f64 = rest[..i].parse().ok()?;
        self.pos += i;
        val.is_finite().then_some(val)
    }
}

struct PathParser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> PathParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn skip_sep(&mut self) {
        let rest = &self.input[self.pos..];
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        self.pos = self.input.len() - trimmed.len();
    }

    fn peek_cmd(&self) -> Option<char> {
        let ch = self.input[self.pos..].chars().next()?;
        ch.is_ascii_alphabetic().then_some(ch)
    }

    fn next_number(&mut self) -> Option<f64> {
        let mut np = NumberParser {
            input: self.input,
            pos: self.pos,
        };
        let v = np.next_number()?;
        self.pos = np.pos;
        Some(v)
    }

    fn next_pair(&mut self) -> Option<(f64, f64)> {
        let x = self.next_number()?;
        let y = self.next_number()?;
        Some((x, y))
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        let b = *self.input.as_bytes().get(self.pos)?;
        match b {
            b'0' => {
                self.pos += 1;
                Some(false)
            }
            b'1' => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic PDF 1.7 writer
// ---------------------------------------------------------------------------

struct PdfEmitter {
    page_w: f64,
    page_h: f64,
    content: String,
    /// `(fill_alpha, stroke_alpha)` pairs mapped to `/GS{i}` resource names.
    ext_gstates: Vec<(f64, f64)>,
}

impl PdfEmitter {
    const fn new(page_w: f64, page_h: f64) -> Self {
        Self {
            page_w,
            page_h,
            content: String::new(),
            ext_gstates: Vec::new(),
        }
    }

    fn push_state(&mut self) {
        self.content.push_str("q\n");
    }

    fn pop_state(&mut self) {
        self.content.push_str("Q\n");
    }

    fn concat_matrix(&mut self, m: Transform) {
        let _ = writeln!(
            self.content,
            "{} {} {} {} {} {} cm",
            fmt_num(m.a),
            fmt_num(m.b),
            fmt_num(m.c),
            fmt_num(m.d),
            fmt_num(m.e),
            fmt_num(m.f),
        );
    }

    fn apply_style(&mut self, style: &StyleState) {
        let fill_alpha = (style.fill_opacity * style.opacity).clamp(0.0, 1.0);
        let stroke_alpha = (style.stroke_opacity * style.opacity).clamp(0.0, 1.0);
        if (fill_alpha - 1.0).abs() > 1e-4 || (stroke_alpha - 1.0).abs() > 1e-4 {
            let key = (
                (fill_alpha * 1000.0).round() / 1000.0,
                (stroke_alpha * 1000.0).round() / 1000.0,
            );
            let idx = if let Some(pos) = self.ext_gstates.iter().position(|k| *k == key) {
                pos
            } else {
                let pos = self.ext_gstates.len();
                self.ext_gstates.push(key);
                pos
            };
            let _ = writeln!(self.content, "/GS{idx} gs");
        }
        if let Some(fill) = style.fill {
            let _ = writeln!(
                self.content,
                "{} {} {} rg",
                fmt_num(fill.r),
                fmt_num(fill.g),
                fmt_num(fill.b)
            );
        }
        if let Some(stroke) = style.stroke {
            let _ = writeln!(
                self.content,
                "{} {} {} RG",
                fmt_num(stroke.r),
                fmt_num(stroke.g),
                fmt_num(stroke.b)
            );
            let _ = writeln!(self.content, "{} w", fmt_num(style.stroke_width));
            let _ = writeln!(self.content, "{} J", style.stroke_linecap);
            let _ = writeln!(self.content, "{} j", style.stroke_linejoin);
            let _ = writeln!(self.content, "{} M", fmt_num(style.stroke_miterlimit));
        }
    }

    fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let _ = writeln!(
            self.content,
            "{} {} {} {} re",
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h)
        );
    }

    fn move_to(&mut self, x: f64, y: f64) {
        let _ = writeln!(self.content, "{} {} m", fmt_num(x), fmt_num(y));
    }

    fn line_to(&mut self, x: f64, y: f64) {
        let _ = writeln!(self.content, "{} {} l", fmt_num(x), fmt_num(y));
    }

    fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
        let _ = writeln!(
            self.content,
            "{} {} {} {} {} {} c",
            fmt_num(x1),
            fmt_num(y1),
            fmt_num(x2),
            fmt_num(y2),
            fmt_num(x3),
            fmt_num(y3)
        );
    }

    fn close_path(&mut self) {
        self.content.push_str("h\n");
    }

    fn no_op(&mut self) {
        self.content.push_str("n\n");
    }

    fn paint(&mut self, style: &StyleState) {
        let op = match (
            style.fill.is_some(),
            style.stroke.is_some(),
            style.fill_even_odd,
        ) {
            (true, true, false) => "B",
            (true, true, true) => "B*",
            (true, false, false) => "f",
            (true, false, true) => "f*",
            (false, true, _) => "S",
            (false, false, _) => "n",
        };
        let _ = writeln!(self.content, "{op}");
    }

    fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

        let mut offsets = Vec::new();
        let write_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, num: usize, body: &[u8]| {
            offsets.push(out.len());
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };

        // 1: Catalog
        write_obj(
            &mut out,
            &mut offsets,
            1,
            b"<< /Type /Catalog /Pages 2 0 R >>",
        );

        // 2: Pages
        write_obj(
            &mut out,
            &mut offsets,
            2,
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        );

        // 3: Page
        let resources = if self.ext_gstates.is_empty() {
            "<< >>".to_owned()
        } else {
            let mut gs_dict = String::from("<< /ExtGState <<");
            for i in 0..self.ext_gstates.len() {
                let obj_num = 5 + i;
                let _ = write!(gs_dict, " /GS{i} {obj_num} 0 R");
            }
            gs_dict.push_str(" >> >>");
            gs_dict
        };
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources {resources} /Contents 4 0 R >>",
            fmt_num(self.page_w),
            fmt_num(self.page_h),
        );
        write_obj(&mut out, &mut offsets, 3, page_dict.as_bytes());

        // 4: Content stream
        let content_bytes = self.content.as_bytes();
        let mut stream_obj =
            format!("<< /Length {} >>\nstream\n", content_bytes.len()).into_bytes();
        stream_obj.extend_from_slice(content_bytes);
        stream_obj.extend_from_slice(b"endstream");
        write_obj(&mut out, &mut offsets, 4, &stream_obj);

        // 5..: ExtGState objects
        for (i, &(ca, cap_a)) in self.ext_gstates.iter().enumerate() {
            let dict = format!(
                "<< /Type /ExtGState /ca {} /CA {} >>",
                fmt_num(ca),
                fmt_num(cap_a)
            );
            write_obj(&mut out, &mut offsets, 5 + i, dict.as_bytes());
        }

        let xref_offset = out.len();
        let total = offsets.len() + 1;
        out.extend_from_slice(format!("xref\n0 {total}\n0000000000 65535 f \n").as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {total} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }
}

/// Formats a float canonically for PDF output, eliminating `-0.0` and redundant trailing zeros.
fn fmt_num(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v };
    let s = format!("{v:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_eps_and_svg_converted_names() {
        assert_eq!(
            original_of("fig-eps-converted-to.pdf").as_deref(),
            Some("fig.eps")
        );
        assert_eq!(
            original_of("diagram-svg-converted-to.pdf").as_deref(),
            Some("diagram.svg")
        );
        assert_eq!(
            original_of("svg-inkscape/diagram_svg-tex.pdf").as_deref(),
            Some("diagram.svg")
        );
        assert_eq!(
            original_of("figs/svg-inkscape/logo_svg-raw.pdf").as_deref(),
            Some("figs/logo.svg")
        );
        assert_eq!(original_of("logo_svg-tex.pdf").as_deref(), Some("logo.svg"));
        assert_eq!(original_of("plain.pdf"), None);

        assert_eq!(
            converted_name("fig.eps").as_deref(),
            Some("fig-eps-converted-to.pdf")
        );
        assert_eq!(
            converted_name("diagram.svg").as_deref(),
            Some("diagram-svg-converted-to.pdf")
        );
        assert_eq!(converted_name("photo.png"), None);
    }

    #[test]
    fn gnuplot_files_produce_actionable_warning() {
        assert!(is_gnuplot_file("plot.gnuplot"));
        assert!(is_gnuplot_file("data/curve.gp"));
        assert!(is_gnuplot_file("chart.PLT"));
        assert!(!is_gnuplot_file("figure.svg"));

        let figures = Figures::default();
        let out = figures.convert("plot.gnuplot", Arc::from(b"plot sin(x)".as_slice()));
        assert!(out.is_none());
        let warnings = figures.warnings("plot.gnuplot");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("gnuplot"));
        assert!(warnings[0].contains("plot.gnuplot"));
        assert!(warnings[0].contains(".table") || warnings[0].contains(".pdf"));

        // Even before convert() is called, warnings() returns guidance for gnuplot scripts.
        let uncached = figures.warnings("other.gp");
        assert_eq!(uncached.len(), 1);
        assert!(uncached[0].contains("gnuplot"));
    }

    #[test]
    fn converts_svg_basic_shapes_to_valid_pdf() {
        let svg = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="200pt" height="100pt" viewBox="0 0 200 100">
  <rect x="10" y="10" width="80" height="40" rx="5" fill="#ff0000" stroke="black" stroke-width="2"/>
  <circle cx="140" cy="40" r="20" fill="steelblue" fill-opacity="0.5"/>
  <ellipse cx="140" cy="80" rx="30" ry="10" fill="none" stroke="rgb(0, 128, 0)"/>
  <line x1="0" y1="0" x2="200" y2="100" stroke="#333" stroke-linecap="round"/>
  <polyline points="10,90 30,70 50,90" fill="none" stroke="orange"/>
  <polygon points="60,90 80,60 100,90" fill="purple"/>
</svg>"##;

        let out = convert_svg(svg).expect("SVG conversion should succeed");
        let pdf_str = String::from_utf8_lossy(&out.pdf);
        assert!(pdf_str.starts_with("%PDF-1.7\n"));
        assert!(pdf_str.contains("/MediaBox [0 0 200 100]"));
        assert!(pdf_str.contains("/ExtGState"));
        assert!(pdf_str.contains("/GS0 gs"));
        assert!(pdf_str.contains("xref\n"));
        assert!(pdf_str.contains("%%EOF\n"));
        assert!(
            out.warnings.is_empty(),
            "unexpected warnings: {:?}",
            out.warnings
        );

        // Determinism: converting again produces byte-identical PDF output.
        let out2 = convert_svg(svg).expect("second SVG conversion should succeed");
        assert_eq!(out.pdf, out2.pdf);
    }

    #[test]
    fn converts_svg_paths_and_group_transforms() {
        let svg = br##"<svg viewBox="0 0 100 100">
  <g transform="translate(10, 20) scale(2) rotate(45, 5, 5)" style="fill: #00f; stroke: #000; stroke-width: 1.5">
    <path d="M 0 0 L 10 0 H 20 V 10 C 20 20 10 20 0 10 S -10 0 0 0 Q 5 -5 10 0 T 20 0 Z"/>
  </g>
</svg>"##;

        let out = convert_svg(svg).expect("path + transform SVG should convert");
        let pdf_str = String::from_utf8_lossy(&out.pdf);
        assert!(pdf_str.contains(" cm\n"));
        assert!(pdf_str.contains(" c\n"));
        assert!(pdf_str.contains(" h\n") || pdf_str.contains("\nh\n"));
        assert!(pdf_str.contains("0 0 1 rg"));
        assert!(pdf_str.contains("1.5 w"));
    }

    #[test]
    fn figures_convert_dispatches_svg_and_caches() {
        let svg = Arc::from(
            br##"<svg viewBox="0 0 50 50"><rect width="50" height="50" fill="red"/></svg>"##
                .as_slice(),
        );
        let figures = Figures::default();
        let pdf1 = figures
            .convert("diagram.svg", Arc::clone(&svg))
            .expect("SVG should convert via Figures");
        let pdf2 = figures
            .convert("diagram.svg", svg)
            .expect("cached SVG should be returned");
        assert!(Arc::ptr_eq(&pdf1, &pdf2));
        assert!(pdf1.starts_with(b"%PDF-1.7"));
    }

    #[test]
    fn malformed_svg_returns_error_without_panicking() {
        assert!(matches!(
            convert_svg(b"<not-svg/>"),
            Err(SvgError::MissingRoot)
        ));
        assert!(matches!(
            convert_svg(&[0xff, 0xfe]),
            Err(SvgError::InvalidUtf8(_))
        ));
        assert!(matches!(
            convert_svg(b"<svg viewBox=\"0 0 0 0\"/>"),
            Err(SvgError::InvalidDimensions)
        ));
    }

    #[test]
    fn fmt_num_canonicalizes_negative_zero() {
        assert_eq!(fmt_num(-0.0), "0");
        assert_eq!(fmt_num(-0.000_01), "0");
        assert_eq!(fmt_num(12.5000), "12.5");
        assert_eq!(fmt_num(42.0), "42");
    }
}
