use std::collections::BTreeMap;
use std::fmt;

use hlx_vfs::ContentHash;
use serde::{Deserialize, Serialize};

use crate::error::SceneError;
use crate::geometry::Size;
use crate::hash::COORD_QUANT_SCALE;

/// Stable handle referencing a font face registered in a [`ResourceRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct FontId(pub u32);

impl FontId {
    /// Constructs a [`FontId`] from its raw `u32` value.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw `u32` handle value.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl fmt::Display for FontId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FontId({})", self.0)
    }
}

/// Stable handle referencing a raster or vector image registered in a [`ResourceRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct ImageId(pub u32);

impl ImageId {
    /// Constructs an [`ImageId`] from its raw `u32` value.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw `u32` handle value.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ImageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ImageId({})", self.0)
    }
}

/// Typographic slant style for a registered font face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FontStyle {
    /// Upright roman face.
    #[default]
    Normal,
    /// True italic face.
    Italic,
    /// Slanted oblique face.
    Oblique,
}

/// Metadata used to register a font face in [`ResourceRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontDescriptor {
    /// Font family name (e.g., `"Latin Modern Roman"`).
    pub family_name: String,
    /// PostScript name (e.g., `"LMRoman10-Regular"`).
    pub postscript_name: String,
    /// Slant style.
    pub style: FontStyle,
    /// OpenType weight class (`1..=1000`, typically `400` normal or `700` bold).
    pub weight: u16,
    /// `blake3` hash of the raw font binary bytes.
    pub content_hash: ContentHash,
    /// Font design units per em (`> 0`, typically `1000` or `2048`).
    pub units_per_em: u16,
}

impl FontDescriptor {
    /// Validates font metadata invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        if self.units_per_em == 0 {
            return Err(SceneError::InvalidMetadata {
                context: "FontDescriptor.units_per_em",
                reason: "units_per_em must be greater than zero",
            });
        }
        if !(1..=1000).contains(&self.weight) {
            return Err(SceneError::InvalidMetadata {
                context: "FontDescriptor.weight",
                reason: "font weight must be within 1..=1000",
            });
        }
        Ok(())
    }
}

/// Registered font face stored in [`ResourceRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontResource {
    /// Assigned stable font handle.
    pub id: FontId,
    /// Font family name.
    pub family_name: String,
    /// PostScript name.
    pub postscript_name: String,
    /// Slant style.
    pub style: FontStyle,
    /// OpenType weight class (`1..=1000`).
    pub weight: u16,
    /// `blake3` hash of the raw font binary bytes.
    pub content_hash: ContentHash,
    /// Font design units per em (`> 0`).
    pub units_per_em: u16,
}

impl FontResource {
    /// Validates font resource metadata invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        if self.units_per_em == 0 {
            return Err(SceneError::InvalidMetadata {
                context: "FontResource.units_per_em",
                reason: "units_per_em must be greater than zero",
            });
        }
        if !(1..=1000).contains(&self.weight) {
            return Err(SceneError::InvalidMetadata {
                context: "FontResource.weight",
                reason: "font weight must be within 1..=1000",
            });
        }
        Ok(())
    }

    fn matches_descriptor(&self, desc: &FontDescriptor) -> bool {
        self.family_name == desc.family_name
            && self.postscript_name == desc.postscript_name
            && self.style == desc.style
            && self.weight == desc.weight
            && self.content_hash == desc.content_hash
            && self.units_per_em == desc.units_per_em
    }
}

/// Encoding format of a registered image or Form XObject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageFormat {
    /// PNG raster image.
    Png,
    /// JPEG raster image.
    Jpeg,
    /// Scalable Vector Graphics image.
    Svg,
    /// Embedded PDF Form XObject.
    PdfXObject,
}

/// Metadata used to register an image resource in [`ResourceRegistry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageDescriptor {
    /// Encoding format of the image payload.
    pub format: ImageFormat,
    /// Intrinsic pixel or point dimensions (`width >= 0`, `height >= 0`).
    pub intrinsic_size: Size,
    /// `blake3` hash of the raw image bytes.
    pub content_hash: ContentHash,
}

impl ImageDescriptor {
    /// Validates image descriptor geometry invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.intrinsic_size.validate()
    }
}

/// Registered image resource stored in [`ResourceRegistry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageResource {
    /// Assigned stable image handle.
    pub id: ImageId,
    /// Encoding format of the image payload.
    pub format: ImageFormat,
    /// Intrinsic pixel or point dimensions.
    pub intrinsic_size: Size,
    /// `blake3` hash of the raw image bytes.
    pub content_hash: ContentHash,
}

impl ImageResource {
    /// Validates image resource geometry invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.intrinsic_size.validate()
    }

    fn matches_descriptor(&self, desc: &ImageDescriptor) -> bool {
        self.format == desc.format
            && self.content_hash == desc.content_hash
            && quantized_eq(self.intrinsic_size.width, desc.intrinsic_size.width)
            && quantized_eq(self.intrinsic_size.height, desc.intrinsic_size.height)
    }
}

fn quantized_eq(lhs: f64, rhs: f64) -> bool {
    let l = if lhs == 0.0 { 0.0 } else { lhs };
    let r = if rhs == 0.0 { 0.0 } else { rhs };
    (l * COORD_QUANT_SCALE).round() == (r * COORD_QUANT_SCALE).round()
}

/// Deterministic registry mapping [`FontId`] and [`ImageId`] handles to resource metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceRegistry {
    fonts: BTreeMap<FontId, FontResource>,
    images: BTreeMap<ImageId, ImageResource>,
    next_font_id: u32,
    next_image_id: u32,
}

impl ResourceRegistry {
    /// Creates an empty [`ResourceRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a font face, deduplicating against existing entries with identical metadata.
    pub fn register_font(&mut self, desc: FontDescriptor) -> Result<FontId, SceneError> {
        desc.validate()?;
        if let Some((&existing_id, _)) = self
            .fonts
            .iter()
            .find(|(_, resource)| resource.matches_descriptor(&desc))
        {
            return Ok(existing_id);
        }
        let id = FontId(self.next_font_id);
        self.next_font_id = self
            .next_font_id
            .checked_add(1)
            .ok_or(SceneError::ResourceIdExhausted { kind: "font" })?;
        self.fonts.insert(
            id,
            FontResource {
                id,
                family_name: desc.family_name,
                postscript_name: desc.postscript_name,
                style: desc.style,
                weight: desc.weight,
                content_hash: desc.content_hash,
                units_per_em: desc.units_per_em,
            },
        );
        Ok(id)
    }

    /// Registers an image resource, deduplicating against existing entries with identical format,
    /// content hash, and quantized intrinsic dimensions.
    pub fn register_image(&mut self, desc: ImageDescriptor) -> Result<ImageId, SceneError> {
        desc.validate()?;
        if let Some((&existing_id, _)) = self
            .images
            .iter()
            .find(|(_, resource)| resource.matches_descriptor(&desc))
        {
            return Ok(existing_id);
        }
        let id = ImageId(self.next_image_id);
        self.next_image_id = self
            .next_image_id
            .checked_add(1)
            .ok_or(SceneError::ResourceIdExhausted { kind: "image" })?;
        self.images.insert(
            id,
            ImageResource {
                id,
                format: desc.format,
                intrinsic_size: desc.intrinsic_size,
                content_hash: desc.content_hash,
            },
        );
        Ok(id)
    }

    /// Inserts or replaces a [`FontResource`] under its explicit [`FontId`].
    pub fn insert_font(&mut self, resource: FontResource) -> Result<(), SceneError> {
        resource.validate()?;
        let id = resource.id;
        self.next_font_id = self.next_font_id.max(id.0.saturating_add(1));
        self.fonts.insert(id, resource);
        Ok(())
    }

    /// Inserts or replaces an [`ImageResource`] under its explicit [`ImageId`].
    pub fn insert_image(&mut self, resource: ImageResource) -> Result<(), SceneError> {
        resource.validate()?;
        let id = resource.id;
        self.next_image_id = self.next_image_id.max(id.0.saturating_add(1));
        self.images.insert(id, resource);
        Ok(())
    }

    /// Looks up a registered font resource by handle.
    #[must_use]
    pub fn font(&self, id: FontId) -> Option<&FontResource> {
        self.fonts.get(&id)
    }

    /// Looks up a registered image resource by handle.
    #[must_use]
    pub fn image(&self, id: ImageId) -> Option<&ImageResource> {
        self.images.get(&id)
    }

    /// Returns an iterator over registered font resources in ascending [`FontId`] order.
    pub fn fonts(&self) -> impl Iterator<Item = &FontResource> {
        self.fonts.values()
    }

    /// Returns an iterator over registered image resources in ascending [`ImageId`] order.
    pub fn images(&self) -> impl Iterator<Item = &ImageResource> {
        self.images.values()
    }

    /// Returns an iterator over registered [`FontId`] handles in ascending order.
    pub fn font_ids(&self) -> impl Iterator<Item = FontId> + '_ {
        self.fonts.keys().copied()
    }

    /// Returns an iterator over registered [`ImageId`] handles in ascending order.
    pub fn image_ids(&self) -> impl Iterator<Item = ImageId> + '_ {
        self.images.keys().copied()
    }

    /// Returns `true` if `id` is registered in this registry.
    #[must_use]
    pub fn contains_font(&self, id: FontId) -> bool {
        self.fonts.contains_key(&id)
    }

    /// Returns `true` if `id` is registered in this registry.
    #[must_use]
    pub fn contains_image(&self, id: ImageId) -> bool {
        self.images.contains_key(&id)
    }

    /// Returns the number of registered font resources.
    #[must_use]
    pub fn font_count(&self) -> usize {
        self.fonts.len()
    }

    /// Returns the number of registered image resources.
    #[must_use]
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// Validates all font and image metadata currently stored in the registry.
    pub fn validate(&self) -> Result<(), SceneError> {
        for font in self.fonts.values() {
            font.validate()?;
        }
        for image in self.images.values() {
            image.validate()?;
        }
        Ok(())
    }
}
