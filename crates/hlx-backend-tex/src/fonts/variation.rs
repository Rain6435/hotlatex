//! Variable font (`fvar`) axis and named-instance parsing, plus synthetic font transforms.

#![forbid(unsafe_code)]

use read_fonts::{FontRef, TableProvider};

/// Artificial glyph transformations requested by `fontspec` or XDV native font flags
/// (`FakeSlant`, `FakeStretch`, `FakeBold`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FontTransform {
    /// Horizontal shear factor (`FakeSlant` / `XDV_FLAG_SLANT`).
    pub(crate) slant: f32,
    /// Horizontal scale factor (`FakeStretch` / `XDV_FLAG_EXTEND`).
    pub(crate) extend: f32,
    /// Synthetic emboldening factor (`FakeBold` / `XDV_FLAG_EMBOLDEN`).
    pub(crate) embolden: f32,
}

impl Default for FontTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl FontTransform {
    /// No artificial slant, stretch, or emboldening.
    pub(crate) const IDENTITY: Self = Self {
        slant: 0.0,
        extend: 1.0,
        embolden: 0.0,
    };

    /// Constructs a canonicalized transform, normalizing `-0.0` to `0.0` and replacing invalid
    /// values (`NaN`, infinities, or zero `extend`) with identity defaults.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(slant: f32, extend: f32, embolden: f32) -> Self {
        let slant = if slant.is_finite() {
            canonicalize_f32(slant)
        } else {
            0.0
        };
        let extend = if extend.is_finite() && extend != 0.0 {
            canonicalize_f32(extend)
        } else {
            1.0
        };
        let embolden = if embolden.is_finite() && embolden > 0.0 {
            canonicalize_f32(embolden)
        } else {
            0.0
        };
        Self {
            slant,
            extend,
            embolden,
        }
    }

    /// Decodes optional 16.16 signed fixed-point values from an XDV `define_native_font` opcode.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn from_xdv_fixed(
        extend: Option<i32>,
        slant: Option<i32>,
        embolden: Option<i32>,
    ) -> Self {
        const SCALE: f64 = 65536.0;
        let to_f32 = |v: i32| (f64::from(v) / SCALE) as f32;
        Self::new(
            slant.map_or(0.0, to_f32),
            extend.map_or(1.0, to_f32),
            embolden.map_or(0.0, to_f32),
        )
    }

    /// Returns `true` when all transform factors are at their identity values.
    #[cfg(test)]
    pub(crate) fn is_identity(self) -> bool {
        self.slant == 0.0 && self.extend == 1.0 && self.embolden == 0.0
    }

    /// Returns `true` when `slant` or `extend` produces a non-identity affine matrix.
    #[cfg(test)]
    pub(crate) fn has_matrix_transform(self) -> bool {
        self.slant != 0.0 || self.extend != 1.0
    }

    /// Returns the horizontal skew matrix `[1, 0, slant, 1, 0, 0]`.
    #[cfg(test)]
    pub(crate) fn skew_matrix(self) -> [f64; 6] {
        [
            1.0,
            0.0,
            canonicalize_f64(f64::from(self.slant)),
            1.0,
            0.0,
            0.0,
        ]
    }

    /// Returns the horizontal stretch matrix `[extend, 0, 0, 1, 0, 0]`.
    #[cfg(test)]
    pub(crate) fn stretch_matrix(self) -> [f64; 6] {
        [
            canonicalize_f64(f64::from(self.extend)),
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
        ]
    }

    /// Returns the combined affine transform matrix `[extend, 0, slant, 1, 0, 0]`.
    ///
    /// Maps `(x, y)` to `(extend * x + slant * y, y)`, matching Type 1 shearing/scaling in
    /// `opentype::CharstringPen`.
    #[cfg(test)]
    pub(crate) fn matrix(self) -> [f64; 6] {
        [
            canonicalize_f64(f64::from(self.extend)),
            0.0,
            canonicalize_f64(f64::from(self.slant)),
            1.0,
            0.0,
            0.0,
        ]
    }

    /// Returns an adjusted OpenType weight class (`1..=1000`) when synthetic bold is requested.
    pub(crate) fn effective_weight(self, base_weight: u16) -> u16 {
        let base = base_weight.clamp(1, 1000);
        if self.embolden <= 0.0 {
            return base;
        }
        // `FakeBold=1.5`..`3.0` should visibly read as bold in weight metadata when outline
        // emboldening or PDF `Tr 2` fill-then-stroke rendering is used.
        let boost = (self.embolden * 100.0).round().clamp(0.0, 500.0) as u16;
        base.saturating_add(boost).min(1000)
    }

    /// Returns the PDF `Tr 2` (fill-and-stroke) line width in points for `FakeBold`, or `None`
    /// when no emboldening is active.
    ///
    /// `xdvipdfmx` strokes glyphs at a small fraction of `font_size_pt * embolden`.
    #[cfg(test)]
    pub(crate) fn fake_bold_stroke_width_pt(self, font_size_pt: f32) -> Option<f32> {
        if self.embolden <= 0.0 || !font_size_pt.is_finite() || font_size_pt <= 0.0 {
            return None;
        }
        let width = canonicalize_f32(font_size_pt * self.embolden * 0.025);
        (width.is_finite() && width > 0.0).then_some(width)
    }

    /// Stable hash key component with canonicalized float bit patterns.
    pub(crate) fn cache_key(self) -> (u32, u32, u32) {
        (
            canonicalize_f32(self.slant).to_bits(),
            canonicalize_f32(self.extend).to_bits(),
            canonicalize_f32(self.embolden).to_bits(),
        )
    }
}

/// Splits a packed FreeType / XDV `face_index` into its TTC face index (lower 16 bits) and
/// optional 1-based `fvar` named instance index (upper 16 bits).
pub(crate) fn split_face_index(packed: u32) -> (u32, Option<u16>) {
    let collection_index = packed & 0xFFFF;
    let raw_instance = (packed >> 16) as u16;
    let instance_index = (raw_instance != 0).then_some(raw_instance);
    (collection_index, instance_index)
}

/// Variation axis metadata parsed from an OpenType `fvar` table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VariationAxis {
    pub(crate) tag: [u8; 4],
    pub(crate) min_value: f32,
    pub(crate) default_value: f32,
    pub(crate) max_value: f32,
}

impl VariationAxis {
    /// Clamps `value` to `[min_value, max_value]` and canonicalizes `-0.0`.
    pub(crate) fn clamp(self, value: f32) -> f32 {
        let clamped = if value.is_finite() {
            value.clamp(self.min_value, self.max_value)
        } else {
            self.default_value
        };
        canonicalize_f32(clamped)
    }
}

/// A single axis coordinate (`tag = value`) for a variable font instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VariationCoord {
    pub(crate) tag: [u8; 4],
    pub(crate) value: f32,
}

impl VariationCoord {
    /// Constructs a canonicalized coordinate pair.
    pub(crate) fn new(tag: [u8; 4], value: f32) -> Self {
        Self {
            tag,
            value: if value.is_finite() {
                canonicalize_f32(value)
            } else {
                0.0
            },
        }
    }
}

/// Resolved axis coordinates for a variable font instance.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VariationInstance {
    /// 1-based named instance index in `fvar`, or `None` for custom axis coordinates.
    pub(crate) index: Option<u16>,
    /// Axis coordinates in `fvar` order (or requested order when no `fvar` table is present).
    pub(crate) coords: Vec<VariationCoord>,
}

impl VariationInstance {
    /// Looks up the coordinate value for a 4-byte OpenType axis tag (e.g. `*b"wght"`).
    pub(crate) fn coord(&self, tag: [u8; 4]) -> Option<f32> {
        self.coords
            .iter()
            .find(|c| c.tag == tag)
            .map(|c| canonicalize_f32(c.value))
    }

    /// Returns the `wght` axis coordinate clamped to OpenType's `1..=1000` weight class.
    pub(crate) fn weight(&self) -> Option<u16> {
        let w = self.coord(*b"wght")?;
        w.is_finite().then(|| w.round().clamp(1.0, 1000.0) as u16)
    }

    /// Returns `true` if the `ital` axis requests italic forms (`>= 0.5`).
    pub(crate) fn is_italic(&self) -> bool {
        self.coord(*b"ital").is_some_and(|v| v >= 0.5)
    }

    /// Returns `true` if the `slnt` axis requests a non-zero slant angle.
    pub(crate) fn is_oblique(&self) -> bool {
        self.coord(*b"slnt").is_some_and(|v| v != 0.0)
    }
}

/// Parses all variation axes from the OpenType `fvar` table in `bytes`.
///
/// Returns an empty list if `bytes` is not a valid SFNT font or has no `fvar` table.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_fvar_axes(bytes: &[u8]) -> Vec<VariationAxis> {
    let Ok(font) = FontRef::from_index(bytes, 0) else {
        return Vec::new();
    };
    let Ok(fvar) = font.fvar() else {
        return Vec::new();
    };
    let Ok(axes) = fvar.axes() else {
        return Vec::new();
    };
    axes.iter()
        .map(|axis| {
            let min_value = canonicalize_f32(axis.min_value().to_f32());
            let default_value = canonicalize_f32(axis.default_value().to_f32());
            let max_value = canonicalize_f32(axis.max_value().to_f32());
            let (min_value, max_value) = if min_value <= max_value {
                (min_value, max_value)
            } else {
                (max_value, min_value)
            };
            VariationAxis {
                tag: axis.axis_tag().to_be_bytes(),
                min_value,
                default_value,
                max_value,
            }
        })
        .collect()
}

/// Resolves the 1-based named instance `instance_index` from the `fvar` table in `bytes`.
///
/// Returns `None` if `instance_index` is `0`, the font has no `fvar` table, or the index is out
/// of range.
pub(crate) fn resolve_named_instance(
    bytes: &[u8],
    instance_index: u16,
) -> Option<VariationInstance> {
    let zero_based = usize::from(instance_index.checked_sub(1)?);
    let font = FontRef::from_index(bytes, 0).ok()?;
    let fvar = font.fvar().ok()?;
    let axes = fvar.axes().ok()?;
    let instances = fvar.instances().ok()?;
    let record = instances.get(zero_based).ok()?;
    let coords = axes
        .iter()
        .zip(record.coordinates.iter())
        .map(|(axis, coord)| {
            let min_value = canonicalize_f32(axis.min_value().to_f32());
            let default_value = canonicalize_f32(axis.default_value().to_f32());
            let max_value = canonicalize_f32(axis.max_value().to_f32());
            let (min_value, max_value) = if min_value <= max_value {
                (min_value, max_value)
            } else {
                (max_value, min_value)
            };
            let parsed_axis = VariationAxis {
                tag: axis.axis_tag().to_be_bytes(),
                min_value,
                default_value,
                max_value,
            };
            VariationCoord::new(parsed_axis.tag, parsed_axis.clamp(coord.get().to_f32()))
        })
        .collect();
    Some(VariationInstance {
        index: Some(instance_index),
        coords,
    })
}

/// Parses an axis specification string such as `"wght=700,wdth=85"` or `"wght=650;ital=1"`.
///
/// Only valid 4-byte ASCII tags with finite numeric values are returned.
#[cfg(test)]
pub(crate) fn parse_variation_spec(spec: &str) -> Vec<VariationCoord> {
    spec.split([',', ';'])
        .filter_map(|entry| {
            let (tag_str, value_str) = entry.split_once('=')?;
            let tag_bytes = tag_str.trim().as_bytes();
            let tag: [u8; 4] = tag_bytes.try_into().ok()?;
            if !tag.iter().all(u8::is_ascii_graphic) {
                return None;
            }
            let value: f32 = value_str.trim().parse().ok()?;
            value.is_finite().then(|| VariationCoord::new(tag, value))
        })
        .collect()
}

/// Canonicalizes `-0.0` to `+0.0` for deterministic hashing and comparisons.
fn canonicalize_f32(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

/// Canonicalizes `-0.0` to `+0.0` for deterministic hashing and comparisons.
#[cfg(test)]
fn canonicalize_f64(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Builds a minimal valid SFNT containing an `fvar` table with the given axes and named
    /// instances for unit testing.
    fn build_test_variable_sfnt(
        axes: &[([u8; 4], f32, f32, f32)],
        instances: &[&[f32]],
    ) -> Vec<u8> {
        let to_fixed = |v: f32| ((v * 65536.0).round() as i32).to_be_bytes();

        let axis_count = axes.len() as u16;
        let instance_count = instances.len() as u16;
        let axis_size: u16 = 20;
        let instance_size: u16 = 4 + axis_count * 4;
        let axes_array_offset: u16 = 16;

        let mut fvar = Vec::new();
        fvar.extend(1u16.to_be_bytes()); // majorVersion
        fvar.extend(0u16.to_be_bytes()); // minorVersion
        fvar.extend(axes_array_offset.to_be_bytes());
        fvar.extend(2u16.to_be_bytes()); // countSizePairs
        fvar.extend(axis_count.to_be_bytes());
        fvar.extend(axis_size.to_be_bytes());
        fvar.extend(instance_count.to_be_bytes());
        fvar.extend(instance_size.to_be_bytes());

        for (idx, (tag, min_v, def_v, max_v)) in axes.iter().enumerate() {
            fvar.extend(*tag);
            fvar.extend(to_fixed(*min_v));
            fvar.extend(to_fixed(*def_v));
            fvar.extend(to_fixed(*max_v));
            fvar.extend(0u16.to_be_bytes()); // flags
            fvar.extend((256 + idx as u16).to_be_bytes()); // axisNameID
        }

        for (idx, coords) in instances.iter().enumerate() {
            fvar.extend((300 + idx as u16).to_be_bytes()); // subfamilyNameID
            fvar.extend(0u16.to_be_bytes()); // flags
            for &coord in *coords {
                fvar.extend(to_fixed(coord));
            }
        }

        // Wrap in a minimal SFNT header with one `fvar` table record.
        let mut out = Vec::new();
        out.extend([0u8, 1, 0, 0]); // sfntVersion (TrueType)
        out.extend(1u16.to_be_bytes()); // numTables
        out.extend(16u16.to_be_bytes()); // searchRange
        out.extend(0u16.to_be_bytes()); // entrySelector
        out.extend(0u16.to_be_bytes()); // rangeShift
        out.extend(*b"fvar");
        out.extend(0u32.to_be_bytes()); // checksum (not checked by FontRef)
        out.extend(28u32.to_be_bytes()); // offset (12 + 16)
        out.extend((fvar.len() as u32).to_be_bytes());
        out.extend(fvar);
        out
    }

    #[test]
    fn slant_stretch_and_bold_transforms() {
        let id = FontTransform::IDENTITY;
        assert!(id.is_identity());
        assert!(!id.has_matrix_transform());
        assert_eq!(id.matrix(), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!(id.fake_bold_stroke_width_pt(10.0), None);
        assert_eq!(id.effective_weight(400), 400);

        // XDV 16.16 fixed-point: extend=1.5, slant=0.3, embolden=3.0
        let fixed = |v: f64| (v * 65536.0).round() as i32;
        let t = FontTransform::from_xdv_fixed(Some(fixed(1.5)), Some(fixed(0.3)), Some(fixed(3.0)));
        assert!(!t.is_identity());
        assert!(t.has_matrix_transform());
        assert_eq!(t.stretch_matrix()[0], 1.5);
        assert!((t.skew_matrix()[2] - 0.3).abs() < 1e-4);
        assert_eq!(t.matrix()[0], 1.5);
        assert!((t.matrix()[2] - 0.3).abs() < 1e-4);
        assert_eq!(t.matrix()[3], 1.0);
        assert_eq!(t.effective_weight(400), 700);
        assert_eq!(t.fake_bold_stroke_width_pt(10.0), Some(0.75));
    }

    #[test]
    fn transform_canonicalizes_negative_zero_and_invalid_values() {
        let neg_zero = FontTransform::new(-0.0, 0.0, -0.0);
        assert_eq!(neg_zero.slant.to_bits(), 0.0f32.to_bits());
        assert_eq!(neg_zero.extend.to_bits(), 1.0f32.to_bits());
        assert_eq!(neg_zero.embolden.to_bits(), 0.0f32.to_bits());
        assert_eq!(neg_zero.cache_key(), FontTransform::IDENTITY.cache_key());

        let bad = FontTransform::new(f32::NAN, f32::INFINITY, -2.0);
        assert!(bad.is_identity());
    }

    #[test]
    fn splits_packed_face_index() {
        assert_eq!(split_face_index(0), (0, None));
        assert_eq!(split_face_index(2), (2, None));
        assert_eq!(split_face_index((1 << 16) | 3), (3, Some(1)));
        assert_eq!(split_face_index(5 << 16), (0, Some(5)));
    }

    #[test]
    fn parses_fvar_axes_and_named_instances() {
        let sfnt = build_test_variable_sfnt(
            &[
                (*b"wght", 100.0, 400.0, 900.0),
                (*b"wdth", 75.0, 100.0, 125.0),
                (*b"ital", 0.0, 0.0, 1.0),
            ],
            &[
                &[400.0, 100.0, 0.0],
                &[700.0, 85.0, 1.0],
                // Out-of-range coordinate should be clamped to max/min.
                &[1200.0, 50.0, 0.0],
            ],
        );

        let axes = parse_fvar_axes(&sfnt);
        assert_eq!(axes.len(), 3);
        assert_eq!(axes[0].tag, *b"wght");
        assert_eq!(axes[0].default_value, 400.0);

        assert!(resolve_named_instance(&sfnt, 0).is_none());
        assert!(resolve_named_instance(&sfnt, 4).is_none());

        let bold_italic = resolve_named_instance(&sfnt, 2).unwrap();
        assert_eq!(bold_italic.index, Some(2));
        assert_eq!(bold_italic.weight(), Some(700));
        assert_eq!(bold_italic.coord(*b"wdth"), Some(85.0));
        assert!(bold_italic.is_italic());
        assert!(!bold_italic.is_oblique());

        let clamped = resolve_named_instance(&sfnt, 3).unwrap();
        assert_eq!(clamped.weight(), Some(900));
        assert_eq!(clamped.coord(*b"wdth"), Some(75.0));
        assert!(!clamped.is_italic());
    }

    #[test]
    fn parses_variation_spec_strings() {
        let coords = parse_variation_spec("wght=650, wdth=90; ital=1, bad=1, wght=nan, slnt=-0.0");
        assert_eq!(coords.len(), 4);
        assert_eq!(coords[0], VariationCoord::new(*b"wght", 650.0));
        assert_eq!(coords[1], VariationCoord::new(*b"wdth", 90.0));
        assert_eq!(coords[2], VariationCoord::new(*b"ital", 1.0));
        assert_eq!(coords[3].tag, *b"slnt");
        assert_eq!(coords[3].value.to_bits(), 0.0f32.to_bits());
    }
}
