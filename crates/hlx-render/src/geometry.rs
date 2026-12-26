use hayro::kurbo::Affine;
use hlx_scene::{Rect, Size};

use crate::error::RenderError;

/// Number of PDF User Space points per inch (`72 pt = 1 in`).
pub const POINTS_PER_INCH: f64 = 72.0;

/// Default rasterization resolution (`1.0x` scale = `72 DPI`).
pub const DEFAULT_DPI: f32 = 72.0;

/// Number of quantized `zoom_bucket` units per DPI (`0.1 DPI` resolution).
///
/// Examples: `72.0 DPI -> 720`, `90.0 DPI -> 900`, `108.0 DPI -> 1080`, `144.0 DPI -> 1440`,
/// `150.0 DPI -> 1500`, `216.0 DPI -> 2160`, `300.0 DPI -> 3000`.
pub const ZOOM_BUCKET_UNITS_PER_DPI: f32 = 10.0;

/// Floating-point rounding tolerance used when converting exact rational point-to-pixel values.
///
/// Prevents values like `612.0 * 150.0 / 72.0 = 1275.0000000000002` from rounding up to `1276`.
const PIXEL_EPSILON: f64 = 1e-9;

/// Clockwise page view rotation in 90-degree increments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Rotation {
    /// Upright (`0°`).
    #[default]
    Deg0,
    /// Rotated `90°` clockwise.
    Deg90,
    /// Rotated `180°` (upside down).
    Deg180,
    /// Rotated `270°` clockwise (`90°` counter-clockwise).
    Deg270,
}

impl Rotation {
    /// Returns the page dimensions in points after applying this rotation.
    #[must_use]
    pub const fn rotated_size(self, size_pt: Size) -> Size {
        match self {
            Self::Deg0 | Self::Deg180 => size_pt,
            Self::Deg90 | Self::Deg270 => Size {
                width: size_pt.height,
                height: size_pt.width,
            },
        }
    }

    /// Returns the 2D affine transform mapping an unrotated top-left Y-down page of size
    /// `(width_pt, height_pt)` into rotated top-left Y-down page space.
    #[must_use]
    pub const fn to_affine(self, width_pt: f64, height_pt: f64) -> Affine {
        match self {
            Self::Deg0 => Affine::IDENTITY,
            Self::Deg90 => Affine::new([0.0, 1.0, -1.0, 0.0, height_pt, 0.0]),
            Self::Deg180 => Affine::new([-1.0, 0.0, 0.0, -1.0, width_pt, height_pt]),
            Self::Deg270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, width_pt]),
        }
    }

    /// Maps an axis-aligned rectangle from unrotated top-left Y-down page space into rotated
    /// top-left Y-down page space.
    #[must_use]
    pub fn transform_rect(self, rect_pt: Rect, page_size_pt: Size) -> Rect {
        let w = page_size_pt.width;
        let h = page_size_pt.height;
        match self {
            Self::Deg0 => rect_pt,
            Self::Deg90 => Rect {
                x: h - rect_pt.max_y(),
                y: rect_pt.x,
                width: rect_pt.height,
                height: rect_pt.width,
            },
            Self::Deg180 => Rect {
                x: w - rect_pt.max_x(),
                y: h - rect_pt.max_y(),
                width: rect_pt.width,
                height: rect_pt.height,
            },
            Self::Deg270 => Rect {
                x: rect_pt.y,
                y: w - rect_pt.max_x(),
                width: rect_pt.height,
                height: rect_pt.width,
            },
        }
    }
}

/// Axis-aligned rectangle in integer pixel coordinates (top-left origin, `+x` right, `+y` down).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PixelRect {
    /// Left edge X coordinate in pixels.
    pub x: u32,
    /// Top edge Y coordinate in pixels.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl PixelRect {
    /// Creates a new [`PixelRect`].
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns the exclusive right edge (`x + width`, saturating on overflow).
    #[must_use]
    pub const fn max_x(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Returns the exclusive bottom edge (`y + height`, saturating on overflow).
    #[must_use]
    pub const fn max_y(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Returns `true` if either dimension is zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` if `self` and `other` share at least one pixel.
    #[must_use]
    pub const fn intersects(&self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.max_x()
            && other.x < self.max_x()
            && self.y < other.max_y()
            && other.y < self.max_y()
    }

    /// Returns the overlapping sub-rectangle of `self` and `other`, or `None` if disjoint.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        let min_x = self.x.max(other.x);
        let min_y = self.y.max(other.y);
        let max_x = self.max_x().min(other.max_x());
        let max_y = self.max_y().min(other.max_y());
        if max_x <= min_x || max_y <= min_y {
            None
        } else {
            Some(Self {
                x: min_x,
                y: min_y,
                width: max_x - min_x,
                height: max_y - min_y,
            })
        }
    }
}

/// Validates and converts a DPI value to a quantized `zoom_bucket` (`0.1 DPI` per unit).
pub fn dpi_to_zoom_bucket(dpi: f32) -> Result<u16, RenderError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(RenderError::InvalidDpi { dpi });
    }
    let scaled = (dpi * ZOOM_BUCKET_UNITS_PER_DPI).round();
    if !scaled.is_finite() || scaled < 1.0 || scaled > f32::from(u16::MAX) {
        return Err(RenderError::InvalidDpi { dpi });
    }
    Ok(scaled as u16)
}

/// Converts a quantized `zoom_bucket` back to its canonical DPI value.
pub fn zoom_bucket_to_dpi(zoom_bucket: u16) -> Result<f32, RenderError> {
    if zoom_bucket == 0 {
        return Err(RenderError::InvalidZoomBucket { zoom_bucket });
    }
    Ok(f32::from(zoom_bucket) / ZOOM_BUCKET_UNITS_PER_DPI)
}

/// Converts a device scale factor (where `1.0` equals `72 DPI`) to a quantized `zoom_bucket`.
pub fn scale_to_zoom_bucket(scale: f32) -> Result<u16, RenderError> {
    dpi_to_zoom_bucket(scale * DEFAULT_DPI)
}

/// Validates a DPI value and returns the exact scale factor `dpi / 72.0`.
pub fn dpi_to_scale(dpi: f32) -> Result<f64, RenderError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(RenderError::InvalidDpi { dpi });
    }
    Ok(f64::from(dpi) / POINTS_PER_INCH)
}

/// Validates that `rect` has finite coordinates, non-negative dimensions, and finite max edges.
pub(crate) fn validate_rect(rect: Rect) -> Result<(), RenderError> {
    rect.validate().map_err(|_| RenderError::InvalidClipRect {
        reason: "coordinates must be finite with non-negative width and height",
    })
}

/// Converts a page dimension in points to an integer pixel count (`>= 1`) using an epsilon guard
/// to avoid floating-point overshoot on exact fractions such as `612 * 150 / 72`.
pub(crate) fn pt_dim_to_px(dim_pt: f64, dpi: f32) -> Result<u32, RenderError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(RenderError::InvalidDpi { dpi });
    }
    if !dim_pt.is_finite() || dim_pt < 0.0 {
        return Err(RenderError::InvalidClipRect {
            reason: "page dimension must be finite and non-negative",
        });
    }
    let exact = (dim_pt * f64::from(dpi)) / POINTS_PER_INCH;
    if !exact.is_finite() {
        return Err(RenderError::SurfaceTooLarge {
            width: u32::MAX,
            height: 0,
            max_dimension: u16::MAX,
        });
    }
    let px = if exact <= PIXEL_EPSILON {
        1.0
    } else {
        (exact - PIXEL_EPSILON).ceil().max(1.0)
    };
    if px > f64::from(u32::MAX) {
        return Err(RenderError::SurfaceTooLarge {
            width: u32::MAX,
            height: 0,
            max_dimension: u16::MAX,
        });
    }
    Ok(px as u32)
}

/// Converts a [`Rect`] in top-left Y-down PDF points to an outward-snapped integer [`PixelRect`]
/// at the given DPI.
pub(crate) fn rect_pt_to_pixel_rect(rect: Rect, dpi: f32) -> Result<PixelRect, RenderError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(RenderError::InvalidDpi { dpi });
    }
    validate_rect(rect)?;

    let dpi_f64 = f64::from(dpi);
    let x0 = (rect.min_x() * dpi_f64) / POINTS_PER_INCH;
    let y0 = (rect.min_y() * dpi_f64) / POINTS_PER_INCH;
    let x1 = (rect.max_x() * dpi_f64) / POINTS_PER_INCH;
    let y1 = (rect.max_y() * dpi_f64) / POINTS_PER_INCH;

    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Err(RenderError::InvalidClipRect {
            reason: "converted pixel coordinates overflow finite f64 range",
        });
    }

    let px_min_x = (x0 + PIXEL_EPSILON).floor().max(0.0);
    let px_min_y = (y0 + PIXEL_EPSILON).floor().max(0.0);
    let px_max_x = if rect.width == 0.0 {
        px_min_x
    } else {
        (x1 - PIXEL_EPSILON).ceil().max(px_min_x)
    }
    .max(0.0);
    let px_max_y = if rect.height == 0.0 {
        px_min_y
    } else {
        (y1 - PIXEL_EPSILON).ceil().max(px_min_y)
    }
    .max(0.0);

    let min_x = clamp_f64_to_u32(px_min_x);
    let min_y = clamp_f64_to_u32(px_min_y);
    let max_x = clamp_f64_to_u32(px_max_x);
    let max_y = clamp_f64_to_u32(px_max_y);

    Ok(PixelRect {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x),
        height: max_y.saturating_sub(min_y),
    })
}

/// Converts source/search highlight rectangles (in top-left Y-down `pt`) into integer pixel
/// rectangles aligned to the exact same coordinate transform used by rendered tiles.
///
/// Returns an empty `Vec` if `dpi` is non-finite or non-positive, and silently skips any invalid
/// rectangles so overlay rendering never panics.
#[must_use]
pub fn highlight_rects_to_pixels(rects: &[Rect], dpi: f32) -> Vec<PixelRect> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Vec::new();
    }
    rects
        .iter()
        .filter_map(|&rect| rect_pt_to_pixel_rect(rect, dpi).ok())
        .collect()
}

/// Converts highlight rectangles (in unrotated top-left Y-down `pt`) into integer pixel
/// rectangles aligned to a rotated page surface at the given DPI.
#[must_use]
pub fn highlight_rects_to_pixels_rotated(
    rects: &[Rect],
    page_size_pt: Size,
    dpi: f32,
    rotation: Rotation,
) -> Vec<PixelRect> {
    if !dpi.is_finite() || dpi <= 0.0 || page_size_pt.validate().is_err() {
        return Vec::new();
    }
    rects
        .iter()
        .filter_map(|&rect| {
            validate_rect(rect).ok()?;
            let rotated = rotation.transform_rect(rect, page_size_pt);
            rect_pt_to_pixel_rect(rotated, dpi).ok()
        })
        .collect()
}

fn clamp_f64_to_u32(value: f64) -> u32 {
    if value <= 0.0 || !value.is_finite() {
        0
    } else if value >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        value as u32
    }
}
