use hlx_span::SpanId;
use serde::{Deserialize, Serialize};

use crate::error::SceneError;
use crate::form::FormField;
use crate::geometry::{Color, Point, Rect, Size, Transform2D};
use crate::hash::compute_page_hashes;
use crate::resource::{FontId, ImageId, ResourceRegistry};

/// Maximum permitted nesting depth for [`GroupItem`] nodes.
pub const MAX_GROUP_DEPTH: usize = 128;

/// Tolerance used when verifying that a [`GroupItem`] bounding box encloses its children.
const BBOX_ENCLOSURE_EPSILON: f64 = 1e-6;

/// Deterministic 256-bit `blake3` digest identifying page visual or PDF-level content.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SceneHash(pub [u8; 32]);

impl SceneHash {
    /// Returns the raw 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes this digest as a 64-character lowercase hexadecimal string.
    #[must_use]
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }
}

impl std::fmt::Debug for SceneHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SceneHash({})", self.to_hex())
    }
}

impl std::fmt::Display for SceneHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Stable identifier for a [`SceneItem`] used for fine-grained diffing and spatial indexing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct ItemId(pub u64);

impl ItemId {
    /// Constructs an [`ItemId`] from its raw `u64` value.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw `u64` identifier value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Deterministically derives a non-zero [`ItemId`] from a [`SpanId`] and occurrence index.
    #[must_use]
    pub fn from_span(span: SpanId, occurrence: u32) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"hlx-scene:item-id:v1");
        hasher.update(&span.into_raw().to_le_bytes());
        hasher.update(&occurrence.to_le_bytes());
        let digest = hasher.finalize();
        let bytes = digest.as_bytes();
        let raw = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        if raw == 0 { Self(1) } else { Self(raw) }
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ItemId({})", self.0)
    }
}

/// Semantic structure role mapped to PDF/UA-2 tagged PDF elements (`ISO 14289-2`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StructTag {
    /// Heading level (`>= 1`, typically `1..=6`).
    Heading(u8),
    /// Standard body paragraph.
    Paragraph,
    /// Mathematical formula with alternate LaTeX source description.
    Formula {
        /// Alternative LaTeX representation for accessibility / screen readers.
        alt_latex: String,
    },
    /// Figure or graphic with descriptive alt text.
    Figure {
        /// Human-readable description of the figure.
        alt_text: String,
    },
    /// Tabular structure.
    Table,
    /// Ordered or unordered list container.
    List,
    /// Individual item within a list.
    ListItem,
    /// Pagination artifact (running header, footer, page number, decorative rule).
    Artifact,
}

impl StructTag {
    /// Validates semantic metadata invariants (e.g., heading level must be `>= 1`).
    pub fn validate(&self) -> Result<(), SceneError> {
        if let Self::Heading(level) = self
            && *level == 0
        {
            return Err(SceneError::InvalidMetadata {
                context: "StructTag::Heading",
                reason: "heading level must be at least 1",
            });
        }
        Ok(())
    }
}

/// Single positioned glyph inside a [`GlyphRun`], retaining lossless Unicode mapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionedGlyph {
    /// Font-specific glyph identifier (GID).
    pub glyph_id: u32,
    /// Horizontal advance in points after placing this glyph.
    pub x_advance: f32,
    /// Horizontal positioning adjustment in points.
    pub x_offset: f32,
    /// Vertical positioning adjustment in points (`+y` down in scene space).
    pub y_offset: f32,
    /// Unicode scalar sequence mapped to this glyph cluster for `/ToUnicode` and selection.
    pub unicode_cluster: String,
}

impl PositionedGlyph {
    /// Validates that all glyph positioning metrics are finite.
    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.x_advance.is_finite() || !self.x_offset.is_finite() || !self.y_offset.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "PositionedGlyph",
                reason: "glyph advance and offsets must be finite",
            });
        }
        Ok(())
    }
}

/// Run of shaped, positioned glyphs sharing a single font face, size, and color.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlyphRun {
    /// Handle to the font face in [`ResourceRegistry`].
    pub font: FontId,
    /// Font size in points (`> 0.0`).
    pub font_size_pt: f32,
    /// Fill color for the glyphs.
    pub color: Color,
    /// Baseline origin in top-left Y-down page coordinates.
    pub origin: Point,
    /// Positioned glyphs in visual emission order.
    pub glyphs: Vec<PositionedGlyph>,
}

impl GlyphRun {
    /// Reconstructs the concatenated Unicode text represented by this glyph run.
    #[must_use]
    pub fn unicode_text(&self) -> String {
        let capacity = self.glyphs.iter().map(|g| g.unicode_cluster.len()).sum();
        let mut out = String::with_capacity(capacity);
        for glyph in &self.glyphs {
            out.push_str(&glyph.unicode_cluster);
        }
        out
    }

    /// Validates font size, color, origin, glyph metrics, and optional font registration.
    pub fn validate(&self, resources: Option<&ResourceRegistry>) -> Result<(), SceneError> {
        if !self.font_size_pt.is_finite() || self.font_size_pt <= 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "GlyphRun.font_size_pt",
                reason: "font size must be finite and greater than zero",
            });
        }
        self.color.validate()?;
        self.origin.validate()?;
        for glyph in &self.glyphs {
            glyph.validate()?;
        }
        if let Some(reg) = resources
            && !reg.contains_font(self.font)
        {
            return Err(SceneError::UnknownFont { font_id: self.font });
        }
        Ok(())
    }
}

/// Vector path construction command in top-left Y-down coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PathCmd {
    /// Starts a new subpath at the given point.
    MoveTo(Point),
    /// Appends a straight line segment to the given point.
    LineTo(Point),
    /// Appends a cubic Bézier curve with two control points and endpoint.
    CubicTo {
        /// First control point.
        ctrl1: Point,
        /// Second control point.
        ctrl2: Point,
        /// End point of the curve.
        to: Point,
    },
    /// Closes the current subpath.
    Close,
}

impl PathCmd {
    /// Validates that all points contained in this path command are finite.
    pub fn validate(&self) -> Result<(), SceneError> {
        match self {
            Self::MoveTo(p) | Self::LineTo(p) => p.validate(),
            Self::CubicTo { ctrl1, ctrl2, to } => {
                ctrl1.validate()?;
                ctrl2.validate()?;
                to.validate()
            }
            Self::Close => Ok(()),
        }
    }
}

/// Winding rule used when filling vector paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FillRule {
    /// Non-zero winding number rule (`f` in PDF).
    #[default]
    NonZero,
    /// Even-odd parity rule (`f*` in PDF).
    EvenOdd,
}

/// Paint attributes for filling a [`PathItem`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FillStyle {
    /// Fill color.
    pub color: Color,
    /// Winding rule.
    pub rule: FillRule,
}

impl FillStyle {
    /// Validates fill color invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.color.validate()
    }
}

/// Line cap style for stroked vector paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineCap {
    /// Flat butt cap (`0 J` in PDF).
    #[default]
    Butt,
    /// Semicircular round cap (`1 J` in PDF).
    Round,
    /// Projecting square cap (`2 J` in PDF).
    Square,
}

/// Line join style for stroked vector paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineJoin {
    /// Pointed miter join (`0 j` in PDF).
    #[default]
    Miter,
    /// Circular round join (`1 j` in PDF).
    Round,
    /// Flattened bevel join (`2 j` in PDF).
    Bevel,
}

/// Paint attributes for stroking a [`PathItem`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrokeStyle {
    /// Stroke color.
    pub color: Color,
    /// Stroke width in points (`>= 0.0`).
    pub width: f64,
    /// End-cap style for open subpaths.
    pub line_cap: LineCap,
    /// Join style at corners between path segments.
    pub line_join: LineJoin,
    /// Miter limit ratio (`>= 1.0`).
    pub miter_limit: f64,
    /// Dash pattern lengths in points (all finite and `>= 0.0`). Empty means solid.
    pub dash_array: Vec<f64>,
    /// Offset into `dash_array` at the start of the stroke.
    pub dash_phase: f64,
}

impl StrokeStyle {
    /// Creates a solid stroke with default butt caps, miter joins, and miter limit `4.0`.
    pub fn solid(color: Color, width: f64) -> Result<Self, SceneError> {
        let style = Self {
            color,
            width,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
            dash_phase: 0.0,
        };
        style.validate()?;
        Ok(style)
    }

    /// Validates stroke color, width, miter limit, dash array, and dash phase.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.color.validate()?;
        if !self.width.is_finite() || self.width < 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "StrokeStyle.width",
                reason: "stroke width must be finite and non-negative",
            });
        }
        if !self.miter_limit.is_finite() || self.miter_limit < 1.0 {
            return Err(SceneError::InvalidGeometry {
                context: "StrokeStyle.miter_limit",
                reason: "miter limit must be finite and at least 1.0",
            });
        }
        if self.dash_array.iter().any(|d| !d.is_finite() || *d < 0.0) {
            return Err(SceneError::InvalidGeometry {
                context: "StrokeStyle.dash_array",
                reason: "dash lengths must be finite and non-negative",
            });
        }
        if !self.dash_phase.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "StrokeStyle.dash_phase",
                reason: "dash phase must be finite",
            });
        }
        Ok(())
    }
}

/// Vector path item covering rules, fraction bars, underlines, borders, and TikZ drawings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathItem {
    /// Ordered path construction commands.
    pub commands: Vec<PathCmd>,
    /// Optional fill style.
    pub fill: Option<FillStyle>,
    /// Optional stroke style.
    pub stroke: Option<StrokeStyle>,
}

impl PathItem {
    /// Validates all path commands and optional fill/stroke styles.
    pub fn validate(&self) -> Result<(), SceneError> {
        for cmd in &self.commands {
            cmd.validate()?;
        }
        if let Some(fill) = &self.fill {
            fill.validate()?;
        }
        if let Some(stroke) = &self.stroke {
            stroke.validate()?;
        }
        Ok(())
    }

    /// Computes the tight axis-aligned bounding box of this path's geometry (including cubic
    /// Bézier extrema), or `None` if the path contains no points.
    pub fn bounds(&self) -> Result<Option<Rect>, SceneError> {
        path_bounds(&self.commands)
    }
}

/// Computes the tight axis-aligned bounding box of a slice of [`PathCmd`]s, accounting for
/// exact cubic Bézier extrema on both X and Y axes.
///
/// Returns `Ok(None)` if the command slice emits no vertices.
pub fn path_bounds(commands: &[PathCmd]) -> Result<Option<Rect>, SceneError> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    let mut include_point = |p: Point| {
        if let Some((min_x, min_y, max_x, max_y)) = &mut bounds {
            *min_x = min_x.min(p.x);
            *min_y = min_y.min(p.y);
            *max_x = max_x.max(p.x);
            *max_y = max_y.max(p.y);
        } else {
            bounds = Some((p.x, p.y, p.x, p.y));
        }
    };

    let mut current: Option<Point> = None;
    let mut subpath_start: Option<Point> = None;

    for cmd in commands {
        cmd.validate()?;
        match *cmd {
            PathCmd::MoveTo(p) => {
                include_point(p);
                current = Some(p);
                subpath_start = Some(p);
            }
            PathCmd::LineTo(p) => {
                include_point(p);
                current = Some(p);
                if subpath_start.is_none() {
                    subpath_start = Some(p);
                }
            }
            PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                let p0 = current.unwrap_or(to);
                include_point(p0);
                include_point(to);
                include_cubic_extrema(p0, ctrl1, ctrl2, to, &mut include_point);
                current = Some(to);
                if subpath_start.is_none() {
                    subpath_start = Some(p0);
                }
            }
            PathCmd::Close => {
                if let Some(start) = subpath_start {
                    include_point(start);
                    current = Some(start);
                }
            }
        }
    }

    match bounds {
        None => Ok(None),
        Some((min_x, min_y, max_x, max_y)) => {
            Rect::from_min_max(min_x, min_y, max_x, max_y).map(Some)
        }
    }
}

fn include_cubic_extrema(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    include_point: &mut impl FnMut(Point),
) {
    let eval_axis = |v0: f64, v1: f64, v2: f64, v3: f64, t: f64| -> f64 {
        let mt = 1.0 - t;
        mt * mt * mt * v0 + 3.0 * mt * mt * t * v1 + 3.0 * mt * t * t * v2 + t * t * t * v3
    };

    for t in cubic_derivative_roots(p0.x, p1.x, p2.x, p3.x)
        .into_iter()
        .flatten()
    {
        include_point(Point {
            x: eval_axis(p0.x, p1.x, p2.x, p3.x, t),
            y: eval_axis(p0.y, p1.y, p2.y, p3.y, t),
        });
    }
    for t in cubic_derivative_roots(p0.y, p1.y, p2.y, p3.y)
        .into_iter()
        .flatten()
    {
        include_point(Point {
            x: eval_axis(p0.x, p1.x, p2.x, p3.x, t),
            y: eval_axis(p0.y, p1.y, p2.y, p3.y, t),
        });
    }
}

/// Returns roots `t ∈ (0, 1)` of the derivative of a 1D cubic Bézier curve.
fn cubic_derivative_roots(v0: f64, v1: f64, v2: f64, v3: f64) -> [Option<f64>; 2] {
    // B'(t) / 3 = a*t^2 + b*t + c
    let a = -v0 + 3.0 * v1 - 3.0 * v2 + v3;
    let b = 2.0 * (v0 - 2.0 * v1 + v2);
    let c = v1 - v0;

    let mut roots = [None, None];
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            let t = -c / b;
            if t > 0.0 && t < 1.0 {
                roots[0] = Some(t);
            }
        }
        return roots;
    }

    let disc = b * b - 4.0 * a * c;
    if disc >= 0.0 {
        let sqrt_disc = disc.sqrt();
        let t1 = (-b - sqrt_disc) / (2.0 * a);
        let t2 = (-b + sqrt_disc) / (2.0 * a);
        if t1 > 0.0 && t1 < 1.0 {
            roots[0] = Some(t1);
        }
        if t2 > 0.0 && t2 < 1.0 {
            roots[1] = Some(t2);
        }
    }
    roots
}

/// Placement of a registered raster/vector image or PDF Form XObject.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImageItem {
    /// Handle to the image resource in [`ResourceRegistry`].
    pub image_id: ImageId,
    /// Destination rectangle in local coordinates before `transform`.
    pub dest_rect: Rect,
    /// Additional affine placement transform applied to `dest_rect`.
    pub transform: Transform2D,
}

impl ImageItem {
    /// Validates destination rectangle, transform, and optional image registration.
    pub fn validate(&self, resources: Option<&ResourceRegistry>) -> Result<(), SceneError> {
        self.dest_rect.validate()?;
        self.transform.validate()?;
        if let Some(reg) = resources
            && !reg.contains_image(self.image_id)
        {
            return Err(SceneError::UnknownImage {
                image_id: self.image_id,
            });
        }
        Ok(())
    }
}

/// Target destination for an interactive PDF link annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LinkTarget {
    /// Internal jump to a 0-based page index and vertical offset in points from top.
    InternalPage {
        /// Target 0-based page index.
        page: u32,
        /// Target vertical position in points (`>= 0.0`, top-left Y-down).
        y_pt: f64,
    },
    /// Internal jump to a named destination string.
    NamedDest(String),
    /// External URI link target.
    ExternalUri(String),
}

impl LinkTarget {
    /// Validates link target geometry invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        if let Self::InternalPage { y_pt, .. } = self
            && (!y_pt.is_finite() || *y_pt < 0.0)
        {
            return Err(SceneError::InvalidGeometry {
                context: "LinkTarget::InternalPage.y_pt",
                reason: "vertical offset must be finite and non-negative",
            });
        }
        Ok(())
    }
}

/// Visible frame of a [`LinkAnnotation`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkBorder {
    /// Line width in points (`> 0.0`).
    pub width_pt: f32,
    /// Line color.
    pub color: Color,
    /// Lengths of the dashes and gaps; empty for a solid line.
    pub dash: Vec<f32>,
    /// Only the bottom edge is drawn.
    pub underline: bool,
}

impl LinkBorder {
    /// Validates the line width, color and dash pattern.
    pub fn validate(&self) -> Result<(), SceneError> {
        let is_length = |v: &f32| v.is_finite() && *v >= 0.0;
        if !is_length(&self.width_pt) || self.width_pt == 0.0 || !self.dash.iter().all(is_length) {
            return Err(SceneError::InvalidGeometry {
                context: "LinkBorder",
                reason: "width must be positive and dash lengths must not be negative",
            });
        }
        self.color.validate()
    }
}

/// Interactive link region attached to a page or group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkAnnotation {
    /// Hit rectangle in page/group coordinates.
    pub rect: Rect,
    /// Link destination.
    pub target: LinkTarget,
    /// Frame that viewers draw around the link on screen, but do not print.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<LinkBorder>,
}

impl LinkAnnotation {
    /// Validates link rectangle and destination metadata.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.rect.validate()?;
        if let Some(border) = &self.border {
            border.validate()?;
        }
        self.target.validate()
    }
}

/// How the colours of a layer mix with what is below it, as PDF defines it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[allow(missing_docs)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    /// All modes.
    pub const ALL: [Self; 16] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// Name of the mode in PDF files.
    #[must_use]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
            Self::ColorDodge => "ColorDodge",
            Self::ColorBurn => "ColorBurn",
            Self::HardLight => "HardLight",
            Self::SoftLight => "SoftLight",
            Self::Difference => "Difference",
            Self::Exclusion => "Exclusion",
            Self::Hue => "Hue",
            Self::Saturation => "Saturation",
            Self::Color => "Color",
            Self::Luminosity => "Luminosity",
        }
    }
}

/// How a [`GroupItem`] is put onto what is below it, apart from its opacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Compositing {
    /// Mixes the colours of the finished group with those below it.
    pub blend_mode: BlendMode,
    /// The children do not see what is below the group, which matters for their blend modes.
    pub isolated: bool,
    /// Each child replaces the ones before it instead of covering them.
    pub knockout: bool,
    /// The children are one picture also if the only one is a PDF figure. Otherwise, each part of
    /// the figure gets the opacity and blend mode, as PDF has it for figures without a group.
    pub grouped: bool,
}

/// Composite group applying an affine transform, optional clip path, and opacity layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupItem {
    /// Affine transform applied to all child items (and clip path region).
    pub transform: Transform2D,
    /// Optional clipping path specified in the group's local coordinate space.
    pub clip: Option<Vec<PathCmd>>,
    /// Winding rule used to evaluate [`Self::clip`].
    #[serde(default)]
    pub clip_rule: FillRule,
    /// Layer opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Further settings of the layer.
    #[serde(default)]
    pub compositing: Compositing,
    /// Child scene items in deterministic back-to-front paint order.
    pub children: Vec<SceneItem>,
}

impl GroupItem {
    /// Whether the children are drawn as one picture before it is put onto the page.
    #[must_use]
    pub fn is_layer(&self) -> bool {
        let Compositing {
            blend_mode,
            isolated,
            knockout,
            grouped: _,
        } = self.compositing;
        self.opacity < 1.0 || blend_mode != BlendMode::Normal || isolated || knockout
    }

    /// Computes the tight axis-aligned bounding box enclosing all transformed (and optionally
    /// clipped) child bounding boxes, or `Rect::ZERO` when empty or completely clipped out.
    pub fn compute_bbox(&self) -> Result<Rect, SceneError> {
        Ok(self.compute_bbox_opt(0)?.unwrap_or(Rect::ZERO))
    }

    pub(crate) fn compute_bbox_opt(&self, depth: usize) -> Result<Option<Rect>, SceneError> {
        if depth > MAX_GROUP_DEPTH {
            return Err(SceneError::NestingTooDeep {
                max_depth: MAX_GROUP_DEPTH,
            });
        }
        self.transform.validate()?;
        validate_opacity(self.opacity)?;

        let clip_bbox = match &self.clip {
            Some(commands) => match path_bounds(commands)? {
                Some(rect) => Some(rect),
                None => return Ok(None),
            },
            None => None,
        };

        let mut acc: Option<Rect> = None;
        for child in &self.children {
            child.bbox.validate()?;
            let clipped = match clip_bbox {
                Some(clip) => match child.bbox.intersection(&clip) {
                    Some(rect) => rect,
                    None => continue,
                },
                None => child.bbox,
            };
            let transformed = self.transform.transform_rect(clipped);
            transformed.validate()?;
            acc = Some(match acc {
                Some(existing) => existing.union(&transformed),
                None => transformed,
            });
        }
        if let Some(rect) = &acc {
            rect.validate()?;
        }
        Ok(acc)
    }
}

/// Visual or semantic primitive stored inside a [`SceneItem`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SceneKind {
    /// Run of positioned glyphs.
    GlyphRun(GlyphRun),
    /// Vector path with optional fill and stroke.
    Path(PathItem),
    /// Raster/vector image or Form XObject placement.
    Image(ImageItem),
    /// Interactive hyperlink annotation (affects `pdf_hash`, not `visual_hash`).
    LinkAnnotation(LinkAnnotation),
    /// Transformed, clipped, and/or composited child group.
    Group(GroupItem),
}

/// Single node in a [`PageScene`] paint tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneItem {
    /// Stable identifier for fine-grained item diffing.
    pub id: ItemId,
    /// Tight axis-aligned bounding box in enclosing coordinates.
    pub bbox: Rect,
    /// Source syntax node span from `hlx-span`.
    pub span: SpanId,
    /// Optional semantic PDF/UA-2 role (affects `pdf_hash`, not `visual_hash`).
    pub struct_tag: Option<StructTag>,
    /// Typed scene payload.
    pub kind: SceneKind,
}

impl SceneItem {
    /// Constructs a validated [`SceneItem`], rejecting invalid geometry or group bounding boxes
    /// that fail to enclose their transformed and clipped children.
    pub fn new(
        id: ItemId,
        bbox: Rect,
        span: SpanId,
        struct_tag: Option<StructTag>,
        kind: SceneKind,
    ) -> Result<Self, SceneError> {
        let item = Self {
            id,
            bbox,
            span,
            struct_tag,
            kind,
        };
        item.validate(None)?;
        Ok(item)
    }

    /// Constructs a [`SceneItem`] wrapping a [`GroupItem`] with its `bbox` computed accurately
    /// from the transformed and clipped children.
    pub fn group(
        id: ItemId,
        span: SpanId,
        struct_tag: Option<StructTag>,
        group: GroupItem,
    ) -> Result<Self, SceneError> {
        let bbox = group.compute_bbox()?;
        Self::new(id, bbox, span, struct_tag, SceneKind::Group(group))
    }

    /// Validates this item and all nested descendants against geometry, nesting depth, and
    /// optional [`ResourceRegistry`] constraints.
    pub fn validate(&self, resources: Option<&ResourceRegistry>) -> Result<(), SceneError> {
        self.validate_with_depth(resources, 0)
    }

    pub(crate) fn validate_with_depth(
        &self,
        resources: Option<&ResourceRegistry>,
        depth: usize,
    ) -> Result<(), SceneError> {
        if depth > MAX_GROUP_DEPTH {
            return Err(SceneError::NestingTooDeep {
                max_depth: MAX_GROUP_DEPTH,
            });
        }
        self.bbox.validate()?;
        if let Some(tag) = &self.struct_tag {
            tag.validate()?;
        }
        match &self.kind {
            SceneKind::GlyphRun(run) => run.validate(resources),
            SceneKind::Path(path) => path.validate(),
            SceneKind::Image(image) => image.validate(resources),
            SceneKind::LinkAnnotation(link) => link.validate(),
            SceneKind::Group(group) => {
                group.transform.validate()?;
                validate_opacity(group.opacity)?;
                if let Some(cmds) = &group.clip {
                    for cmd in cmds {
                        cmd.validate()?;
                    }
                }
                for child in &group.children {
                    child.validate_with_depth(resources, depth + 1)?;
                }
                if let Some(expected) = group.compute_bbox_opt(depth)?
                    && !rect_encloses_with_epsilon(&self.bbox, &expected, BBOX_ENCLOSURE_EPSILON)
                {
                    return Err(SceneError::InvalidGeometry {
                        context: "Group.bbox",
                        reason: "group bbox does not enclose transformed and clipped children",
                    });
                }
                Ok(())
            }
        }
    }
}

/// Complete universal intermediate representation of a single typeset page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageScene {
    /// 0-based page index within the document.
    pub page_index: u32,
    /// MediaBox page dimensions in points (`pt`).
    pub size: Size,
    /// Canonical hash over rendering-relevant visual content only.
    pub visual_hash: SceneHash,
    /// Canonical hash over visual content plus PDF semantics (`StructTag`, links, Unicode text).
    pub pdf_hash: SceneHash,
    /// Ordered scene items in deterministic back-to-front paint order.
    pub items: Vec<SceneItem>,
    /// Interactive PDF AcroForm widget fields attached to this page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub form_fields: Vec<FormField>,
}

impl PageScene {
    /// Constructs a validated [`PageScene`] and computes its canonical `visual_hash` and
    /// `pdf_hash` using `resources`.
    pub fn new(
        page_index: u32,
        size: Size,
        items: Vec<SceneItem>,
        resources: &ResourceRegistry,
    ) -> Result<Self, SceneError> {
        let mut page = Self {
            page_index,
            size,
            visual_hash: SceneHash([0u8; 32]),
            pdf_hash: SceneHash([0u8; 32]),
            items,
            form_fields: Vec::new(),
        };
        let hashes = compute_page_hashes(&page, resources)?;
        page.visual_hash = hashes.visual_hash;
        page.pdf_hash = hashes.pdf_hash;
        Ok(page)
    }

    /// Attaches interactive AcroForm fields to this page and recomputes its canonical hashes.
    pub fn with_form_fields(
        mut self,
        form_fields: Vec<FormField>,
        resources: &ResourceRegistry,
    ) -> Result<Self, SceneError> {
        self.form_fields = form_fields;
        self.recompute_hashes(resources)?;
        Ok(self)
    }

    /// Validates page dimensions, item geometry, nesting depth, resource references, and form fields.
    pub fn validate(&self, resources: &ResourceRegistry) -> Result<(), SceneError> {
        self.size.validate()?;
        for item in &self.items {
            item.validate_with_depth(Some(resources), 0)?;
        }
        for field in &self.form_fields {
            field.validate()?;
        }
        Ok(())
    }

    /// Recomputes and stores canonical [`Self::visual_hash`] and [`Self::pdf_hash`].
    pub fn recompute_hashes(&mut self, resources: &ResourceRegistry) -> Result<(), SceneError> {
        let hashes = compute_page_hashes(self, resources)?;
        self.visual_hash = hashes.visual_hash;
        self.pdf_hash = hashes.pdf_hash;
        Ok(())
    }

    /// Returns the PDF-level canonical content hash (equivalent to [`Self::pdf_hash`]).
    #[must_use]
    pub const fn content_hash(&self) -> SceneHash {
        self.pdf_hash
    }
}

fn validate_opacity(opacity: f32) -> Result<(), SceneError> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(SceneError::InvalidGeometry {
            context: "GroupItem.opacity",
            reason: "opacity must be finite and within [0.0, 1.0]",
        });
    }
    Ok(())
}

fn rect_encloses_with_epsilon(outer: &Rect, inner: &Rect, eps: f64) -> bool {
    inner.min_x() + eps >= outer.min_x()
        && inner.max_x() - eps <= outer.max_x()
        && inner.min_y() + eps >= outer.min_y()
        && inner.max_y() - eps <= outer.max_y()
}
