use serde::{Deserialize, Serialize};

use crate::error::SceneError;

/// Canonical 2D point in PDF User Space points (`pt`, 1/72 inch).
///
/// Inside `hlx-scene`, the origin `(0, 0)` is the **top-left** corner of the page, with `+x`
/// extending right and `+y` extending down. Use [`Self::to_pdf_coords`] (or the free helper
/// [`to_pdf_coords`]) to convert to PDF's bottom-left Y-up coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point {
    /// Horizontal coordinate in points (`+x` right).
    pub x: f64,
    /// Vertical coordinate in points (`+y` down).
    pub y: f64,
}

impl Point {
    /// Origin point `(0.0, 0.0)`.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Constructs a validated [`Point`], rejecting `NaN` and infinite coordinates.
    pub fn new(x: f64, y: f64) -> Result<Self, SceneError> {
        let point = Self { x, y };
        point.validate()?;
        Ok(point)
    }

    /// Validates that both coordinates are finite.
    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.x.is_finite() || !self.y.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Point",
                reason: "coordinates must be finite",
            });
        }
        Ok(())
    }

    /// Converts this point from top-left Y-down scene space to bottom-left Y-up PDF User Space.
    pub fn to_pdf_coords(self, page_height_pt: f64) -> Result<Self, SceneError> {
        self.validate()?;
        validate_page_height(page_height_pt)?;
        let y_pdf = page_height_pt - self.y;
        if !y_pdf.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Point::to_pdf_coords",
                reason: "converted coordinate is not finite",
            });
        }
        Ok(Self {
            x: normalize_zero(self.x),
            y: normalize_zero(y_pdf),
        })
    }
}

/// Converts a [`Point`] from top-left Y-down scene space to bottom-left Y-up PDF User Space.
pub fn to_pdf_coords(point: Point, page_height_pt: f64) -> Result<Point, SceneError> {
    point.to_pdf_coords(page_height_pt)
}

/// Non-negative 2D dimensions in PDF User Space points (`pt`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Size {
    /// Width in points (`>= 0.0`).
    pub width: f64,
    /// Height in points (`>= 0.0`).
    pub height: f64,
}

impl Size {
    /// Standard US Letter page dimensions (`612.0 × 792.0 pt`).
    pub const US_LETTER: Self = Self {
        width: 612.0,
        height: 792.0,
    };

    /// Standard ISO A4 page dimensions (`595.28 × 841.89 pt`).
    pub const A4: Self = Self {
        width: 595.28,
        height: 841.89,
    };

    /// Constructs a validated [`Size`], rejecting non-finite or negative values.
    pub fn new(width: f64, height: f64) -> Result<Self, SceneError> {
        let size = Self { width, height };
        size.validate()?;
        Ok(size)
    }

    /// Validates that both dimensions are finite and non-negative.
    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.width.is_finite() || !self.height.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Size",
                reason: "dimensions must be finite",
            });
        }
        if self.width < 0.0 || self.height < 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "Size",
                reason: "dimensions must be non-negative",
            });
        }
        Ok(())
    }

    /// Returns the area `width * height` in square points.
    #[must_use]
    pub fn area(self) -> f64 {
        self.width * self.height
    }

    /// Returns a [`Rect`] anchored at `(0.0, 0.0)` with this size.
    #[must_use]
    pub const fn to_rect(self) -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            width: self.width,
            height: self.height,
        }
    }
}

/// Axis-aligned rectangle in top-left Y-down PDF User Space points (`pt`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge X coordinate.
    pub x: f64,
    /// Top edge Y coordinate (in top-left Y-down scene space).
    pub y: f64,
    /// Non-negative width (`>= 0.0`).
    pub width: f64,
    /// Non-negative height (`>= 0.0`).
    pub height: f64,
}

impl Rect {
    /// Empty zero rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Constructs a validated [`Rect`], rejecting non-finite values, negative dimensions, or
    /// overflowing edges.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Result<Self, SceneError> {
        let rect = Self {
            x,
            y,
            width,
            height,
        };
        rect.validate()?;
        Ok(rect)
    }

    /// Constructs a validated [`Rect`] from minimum and maximum edge coordinates.
    pub fn from_min_max(
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
    ) -> Result<Self, SceneError> {
        if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Rect::from_min_max",
                reason: "bounds must be finite",
            });
        }
        if max_x < min_x || max_y < min_y {
            return Err(SceneError::InvalidGeometry {
                context: "Rect::from_min_max",
                reason: "max bound must be greater than or equal to min bound",
            });
        }
        Self::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }

    /// Validates that all fields and derived max edges are finite and dimensions are non-negative.
    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
        {
            return Err(SceneError::InvalidGeometry {
                context: "Rect",
                reason: "coordinates and dimensions must be finite",
            });
        }
        if self.width < 0.0 || self.height < 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "Rect",
                reason: "width and height must be non-negative",
            });
        }
        if !self.max_x().is_finite() || !self.max_y().is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Rect",
                reason: "rectangle edges overflow finite f64 range",
            });
        }
        Ok(())
    }

    /// Returns the left edge coordinate.
    #[must_use]
    pub const fn min_x(&self) -> f64 {
        self.x
    }

    /// Returns the top edge coordinate.
    #[must_use]
    pub const fn min_y(&self) -> f64 {
        self.y
    }

    /// Returns the right edge coordinate (`x + width`).
    #[must_use]
    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }

    /// Returns the bottom edge coordinate (`y + height`).
    #[must_use]
    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }

    /// Returns the geometric center point of this rectangle.
    #[must_use]
    pub fn center(&self) -> Point {
        Point {
            x: self.x + self.width * 0.5,
            y: self.y + self.height * 0.5,
        }
    }

    /// Returns the dimensions of this rectangle.
    #[must_use]
    pub const fn size(&self) -> Size {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    /// Returns the area `width * height` in square points.
    #[must_use]
    pub fn area(&self) -> f64 {
        self.width * self.height
    }

    /// Returns `true` if either dimension is zero (or negative, if unvalidated).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Returns the smallest axis-aligned rectangle enclosing both `self` and `other`.
    #[must_use]
    pub fn union(&self, other: &Rect) -> Rect {
        let min_x = self.min_x().min(other.min_x());
        let min_y = self.min_y().min(other.min_y());
        let max_x = self.max_x().max(other.max_x());
        let max_y = self.max_y().max(other.max_y());
        Rect {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }

    /// Returns the overlapping rectangle of `self` and `other`, or `None` if disjoint.
    #[must_use]
    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let min_x = self.min_x().max(other.min_x());
        let min_y = self.min_y().max(other.min_y());
        let max_x = self.max_x().min(other.max_x());
        let max_y = self.max_y().min(other.max_y());
        if max_x < min_x || max_y < min_y {
            None
        } else {
            Some(Rect {
                x: min_x,
                y: min_y,
                width: max_x - min_x,
                height: max_y - min_y,
            })
        }
    }

    /// Returns `true` if `self` and `other` overlap under closed-interval semantics.
    #[must_use]
    pub fn intersects(&self, other: &Rect) -> bool {
        self.min_x() <= other.max_x()
            && self.max_x() >= other.min_x()
            && self.min_y() <= other.max_y()
            && self.max_y() >= other.min_y()
    }

    /// Returns `true` if `point` lies inside or on the boundary of `self`.
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.min_x()
            && point.x <= self.max_x()
            && point.y >= self.min_y()
            && point.y <= self.max_y()
    }

    /// Returns `true` if `other` lies completely inside or on the boundary of `self`.
    #[must_use]
    pub fn contains_rect(&self, other: &Rect) -> bool {
        other.min_x() >= self.min_x()
            && other.max_x() <= self.max_x()
            && other.min_y() >= self.min_y()
            && other.max_y() <= self.max_y()
    }

    /// Expands (or shrinks when negative) all four sides uniformly by `margin` points.
    ///
    /// If shrinking would invert an axis, that axis collapses to the center with extent `0.0`.
    pub fn inflate(&self, margin: f64) -> Result<Self, SceneError> {
        self.inflate_xy(margin, margin)
    }

    /// Expands (or shrinks when negative) horizontal sides by `dx` and vertical sides by `dy`.
    ///
    /// If shrinking would invert an axis, that axis collapses to the center with extent `0.0`.
    pub fn inflate_xy(&self, dx: f64, dy: f64) -> Result<Self, SceneError> {
        self.validate()?;
        if !dx.is_finite() || !dy.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Rect::inflate_xy",
                reason: "inflation amounts must be finite",
            });
        }
        let (x, width) = if self.width + 2.0 * dx < 0.0 {
            (self.x + self.width * 0.5, 0.0)
        } else {
            (self.x - dx, self.width + 2.0 * dx)
        };
        let (y, height) = if self.height + 2.0 * dy < 0.0 {
            (self.y + self.height * 0.5, 0.0)
        } else {
            (self.y - dy, self.height + 2.0 * dy)
        };
        Self::new(x, y, width, height)
    }

    /// Converts this rectangle from top-left Y-down scene space to bottom-left Y-up PDF space.
    pub fn to_pdf_coords(&self, page_height_pt: f64) -> Result<Self, SceneError> {
        self.validate()?;
        validate_page_height(page_height_pt)?;
        let y_pdf = page_height_pt - (self.y + self.height);
        Self::new(
            normalize_zero(self.x),
            normalize_zero(y_pdf),
            normalize_zero(self.width),
            normalize_zero(self.height),
        )
    }

    /// Converts this rectangle to a PDF `[llx, lly, urx, ury]` bounding box array.
    pub fn to_pdf_bbox(&self, page_height_pt: f64) -> Result<[f64; 4], SceneError> {
        let pdf_rect = self.to_pdf_coords(page_height_pt)?;
        let urx = pdf_rect.max_x();
        let ury = pdf_rect.max_y();
        if !urx.is_finite() || !ury.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Rect::to_pdf_bbox",
                reason: "converted bbox is not finite",
            });
        }
        Ok([
            normalize_zero(pdf_rect.x),
            normalize_zero(pdf_rect.y),
            normalize_zero(urx),
            normalize_zero(ury),
        ])
    }
}

/// 6-element 2D affine transformation matrix `[a, b, c, d, e, f]`.
///
/// Matches the PDF matrix operator (`cm`) convention:
/// `(x', y') = (a*x + c*y + e, b*x + d*y + f)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform2D(pub [f64; 6]);

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    /// Identity transformation matrix `[1, 0, 0, 1, 0, 0]`.
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// Constructs a validated [`Transform2D`] from `[a, b, c, d, e, f]`.
    pub fn new(matrix: [f64; 6]) -> Result<Self, SceneError> {
        let transform = Self(matrix);
        transform.validate()?;
        Ok(transform)
    }

    /// Constructs a validated [`Transform2D`] from individual components.
    pub fn from_components(
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        e: f64,
        f: f64,
    ) -> Result<Self, SceneError> {
        Self::new([a, b, c, d, e, f])
    }

    /// Constructs a translation matrix by `(tx, ty)`.
    pub fn translate(tx: f64, ty: f64) -> Result<Self, SceneError> {
        Self::from_components(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    /// Constructs a scaling matrix by `(sx, sy)`.
    pub fn scale(sx: f64, sy: f64) -> Result<Self, SceneError> {
        Self::from_components(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// Constructs a rotation matrix by `radians` (clockwise in top-left Y-down space).
    pub fn rotate(radians: f64) -> Result<Self, SceneError> {
        if !radians.is_finite() {
            return Err(SceneError::InvalidGeometry {
                context: "Transform2D::rotate",
                reason: "angle must be finite",
            });
        }
        let (sin, cos) = radians.sin_cos();
        Self::from_components(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// Matrix entry `a` (x scale).
    #[must_use]
    pub const fn a(&self) -> f64 {
        self.0[0]
    }

    /// Matrix entry `b` (y skew).
    #[must_use]
    pub const fn b(&self) -> f64 {
        self.0[1]
    }

    /// Matrix entry `c` (x skew).
    #[must_use]
    pub const fn c(&self) -> f64 {
        self.0[2]
    }

    /// Matrix entry `d` (y scale).
    #[must_use]
    pub const fn d(&self) -> f64 {
        self.0[3]
    }

    /// Matrix entry `e` (x translation).
    #[must_use]
    pub const fn e(&self) -> f64 {
        self.0[4]
    }

    /// Matrix entry `f` (y translation).
    #[must_use]
    pub const fn f(&self) -> f64 {
        self.0[5]
    }

    /// Returns the underlying 6-element array `[a, b, c, d, e, f]`.
    #[must_use]
    pub const fn as_array(&self) -> [f64; 6] {
        self.0
    }

    /// Returns `true` if this matrix is equal to [`Self::IDENTITY`].
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.0 == Self::IDENTITY.0
    }

    /// Validates that all six matrix entries are finite.
    pub fn validate(&self) -> Result<(), SceneError> {
        if self.0.iter().any(|v| !v.is_finite()) {
            return Err(SceneError::InvalidGeometry {
                context: "Transform2D",
                reason: "matrix entries must be finite",
            });
        }
        Ok(())
    }

    /// Multiplies `self` by `rhs` such that
    /// `self.multiply(rhs).transform_point(p) == self.transform_point(rhs.transform_point(p))`.
    #[must_use]
    pub fn multiply(&self, rhs: &Self) -> Self {
        let [a1, b1, c1, d1, e1, f1] = self.0;
        let [a2, b2, c2, d2, e2, f2] = rhs.0;
        Self([
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        ])
    }

    /// Applies this affine transformation to `point`.
    #[must_use]
    pub fn transform_point(&self, point: Point) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point {
            x: a * point.x + c * point.y + e,
            y: b * point.x + d * point.y + f,
        }
    }

    /// Transforms all four corners of `rect` and returns the tight enclosing axis-aligned box.
    #[must_use]
    pub fn transform_rect(&self, rect: Rect) -> Rect {
        let corners = [
            self.transform_point(Point {
                x: rect.min_x(),
                y: rect.min_y(),
            }),
            self.transform_point(Point {
                x: rect.max_x(),
                y: rect.min_y(),
            }),
            self.transform_point(Point {
                x: rect.min_x(),
                y: rect.max_y(),
            }),
            self.transform_point(Point {
                x: rect.max_x(),
                y: rect.max_y(),
            }),
        ];
        let mut min_x = corners[0].x;
        let mut max_x = corners[0].x;
        let mut min_y = corners[0].y;
        let mut max_y = corners[0].y;
        for corner in &corners[1..] {
            min_x = min_x.min(corner.x);
            max_x = max_x.max(corner.x);
            min_y = min_y.min(corner.y);
            max_y = max_y.max(corner.y);
        }
        Rect {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }

    /// Converts this transform from top-left Y-down scene space to bottom-left Y-up PDF space.
    ///
    /// Satisfies `T_pdf(to_pdf_coords(p, H)) == to_pdf_coords(T(p), H)` for any point `p`.
    pub fn to_pdf_coords(&self, page_height_pt: f64) -> Result<Self, SceneError> {
        self.validate()?;
        validate_page_height(page_height_pt)?;
        let [a, b, c, d, e, f] = self.0;
        let h = page_height_pt;
        Self::from_components(
            normalize_zero(a),
            normalize_zero(-b),
            normalize_zero(-c),
            normalize_zero(d),
            normalize_zero(c * h + e),
            normalize_zero((1.0 - d) * h - f),
        )
    }
}

/// Device-independent color specification supporting sRGB, CMYK, and grayscale for PDF/A output.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Color {
    /// 8-bit per channel sRGB with alpha.
    Rgba8 {
        /// Red channel (`0..=255`).
        r: u8,
        /// Green channel (`0..=255`).
        g: u8,
        /// Blue channel (`0..=255`).
        b: u8,
        /// Alpha channel (`0` transparent, `255` opaque).
        a: u8,
    },
    /// Subtractive DeviceCMYK color with channels in `[0.0, 1.0]`.
    Cmyk {
        /// Cyan channel (`0.0..=1.0`).
        c: f32,
        /// Magenta channel (`0.0..=1.0`).
        m: f32,
        /// Yellow channel (`0.0..=1.0`).
        y: f32,
        /// Key/black channel (`0.0..=1.0`).
        k: f32,
    },
    /// DeviceGray intensity in `[0.0, 1.0]` (`0.0` black, `1.0` white).
    Gray(f32),
}

impl Default for Color {
    fn default() -> Self {
        Self::BLACK
    }
}

impl Color {
    /// Opaque sRGB black.
    pub const BLACK: Self = Self::Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    /// Opaque sRGB white.
    pub const WHITE: Self = Self::Rgba8 {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    /// Fully transparent sRGB black.
    pub const TRANSPARENT: Self = Self::Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    /// Constructs an opaque sRGB color.
    #[must_use]
    pub const fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::Rgba8 { r, g, b, a: 255 }
    }

    /// Constructs an sRGB color with explicit alpha.
    #[must_use]
    pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::Rgba8 { r, g, b, a }
    }

    /// Constructs a validated CMYK color with all channels in `[0.0, 1.0]`.
    pub fn cmyk(c: f32, m: f32, y: f32, k: f32) -> Result<Self, SceneError> {
        let color = Self::Cmyk { c, m, y, k };
        color.validate()?;
        Ok(color)
    }

    /// Constructs a validated grayscale color in `[0.0, 1.0]`.
    pub fn gray(level: f32) -> Result<Self, SceneError> {
        let color = Self::Gray(level);
        color.validate()?;
        Ok(color)
    }

    /// Validates that any floating-point color channels are finite and within `[0.0, 1.0]`.
    pub fn validate(&self) -> Result<(), SceneError> {
        match *self {
            Self::Rgba8 { .. } => Ok(()),
            Self::Cmyk { c, m, y, k } => {
                for ch in [c, m, y, k] {
                    if !ch.is_finite() || !(0.0..=1.0).contains(&ch) {
                        return Err(SceneError::InvalidGeometry {
                            context: "Color::Cmyk",
                            reason: "CMYK channels must be finite and within [0.0, 1.0]",
                        });
                    }
                }
                Ok(())
            }
            Self::Gray(level) => {
                if !level.is_finite() || !(0.0..=1.0).contains(&level) {
                    return Err(SceneError::InvalidGeometry {
                        context: "Color::Gray",
                        reason: "gray channel must be finite and within [0.0, 1.0]",
                    });
                }
                Ok(())
            }
        }
    }
}

pub(crate) fn validate_page_height(page_height_pt: f64) -> Result<(), SceneError> {
    if !page_height_pt.is_finite() || page_height_pt < 0.0 {
        return Err(SceneError::InvalidGeometry {
            context: "to_pdf_coords",
            reason: "page_height_pt must be finite and non-negative",
        });
    }
    Ok(())
}

#[inline]
pub(crate) fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}
