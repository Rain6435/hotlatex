//! Finds and loads the fonts named in XDV output.
//!
//! XDV names two kinds of fonts. *Native* fonts are OpenType files given by path, with text already
//! turned into glyph IDs. *TeX* fonts (`cmmi10`, `ptmr8t`) are given by name: their metrics are in a
//! `.tfm` file, and `pdftex.map` names the Type 1 file with the outlines, unless a virtual font
//! (`.vf`) assembles the characters from other TeX fonts. Some fonts only exist as pictures (`.pk`).

mod map;
mod opentype;
mod pk;
mod tfm;
mod variation;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use hlx_backend::{FontSlot, builtin_font_bytes};
use hlx_scene::{ContentHash, FontDescriptor, FontStyle};
use read_fonts::ps::agl;
use ttf_parser::{Face, GlyphId};

use self::map::FontMap;
pub(crate) use self::map::MapEntry;
use self::opentype::ConvertedFont;
pub(crate) use self::tfm::VfCommand;
use self::tfm::{Tfm, VirtualFont};
use self::variation::{FontTransform, VariationInstance, resolve_named_instance, split_face_index};

/// Font map that `xdvipdfmx` and pdfTeX read.
const FONT_MAP: &str = "pdftex.map";

/// Dots per inch of the fonts of pictures that are used, at any size. It is the setting of TeX Live.
const PICTURE_RESOLUTION: u32 = 600;

/// Virtual fonts may use other virtual fonts; deeper nesting than this is a cycle.
const MAX_VIRTUAL_DEPTH: usize = 8;

/// Reads files on behalf of [`FontLoader`].
pub(crate) trait FontFiles {
    /// Finds a file by name in the project, bundles and TeX trees.
    fn find(&mut self, name: &str) -> Option<Arc<[u8]>>;
    /// Reads a font at the path reported by the worker, which may be a project or a system file.
    fn read_path(&mut self, path: &str) -> Option<Arc<[u8]>>;
}

/// Embeddable OpenType font.
#[derive(Debug)]
pub(crate) struct OutlineFont {
    pub(crate) descriptor: FontDescriptor,
    bytes: Arc<[u8]>,
    units_per_em: f32,
    /// See [`ConvertedFont::first_glyph`].
    first_glyph: u16,
    /// Selected variable font instance coordinates, if a non-default `fvar` instance was asked for.
    #[allow(dead_code)]
    variation: Option<VariationInstance>,
    /// Synthetic slant, stretch, and bold factors requested by `fontspec` / XDV flags.
    #[allow(dead_code)]
    transform: FontTransform,
    /// Lowest and highest point per glyph in em, computed on first use.
    extents: Mutex<HashMap<u32, Option<(f32, f32)>>>,
}

impl OutlineFont {
    fn new(bytes: Arc<[u8]>, name: &str) -> Result<Self, String> {
        Self::new_with_options(bytes, name, None, FontTransform::IDENTITY)
    }

    fn new_with_options(
        bytes: Arc<[u8]>,
        name: &str,
        variation: Option<VariationInstance>,
        transform: FontTransform,
    ) -> Result<Self, String> {
        let face = Face::parse(&bytes, 0).map_err(|err| err.to_string())?;
        let tables = face.tables();
        if tables.glyf.is_none() && tables.cff.is_none() {
            return Err("it has no TrueType or CFF outlines".to_owned());
        }
        let mut style = if face.is_italic() {
            FontStyle::Italic
        } else if face.is_oblique() {
            FontStyle::Oblique
        } else {
            FontStyle::Normal
        };
        let mut weight = face.weight().to_number().clamp(1, 1000);
        if let Some(instance) = &variation {
            if let Some(var_weight) = instance.weight() {
                weight = var_weight;
            }
            if instance.is_italic() {
                style = FontStyle::Italic;
            } else if instance.is_oblique() && style == FontStyle::Normal {
                style = FontStyle::Oblique;
            }
        }
        if transform.slant != 0.0 && style == FontStyle::Normal {
            style = FontStyle::Oblique;
        }
        weight = transform.effective_weight(weight);
        let units_per_em = face.units_per_em().max(1);
        let descriptor = FontDescriptor {
            family_name: name.to_owned(),
            postscript_name: name.to_owned(),
            style,
            weight,
            content_hash: ContentHash::hash_bytes(&bytes),
            units_per_em,
        };
        Ok(Self {
            descriptor,
            units_per_em: f32::from(units_per_em),
            first_glyph: 0,
            variation,
            transform,
            bytes,
            extents: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn file(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }

    /// The glyph at `position` in the font file, which differs for Type 1 fonts.
    pub(crate) fn glyph_at(&self, position: u32) -> u32 {
        match u32::from(self.first_glyph) {
            0 => position,
            first if position == 0 => first,
            first if position == first => 0,
            _ => position,
        }
    }

    /// Returns the lowest and highest point of a glyph above the baseline, in em.
    pub(crate) fn extent(&self, glyph: u32) -> Option<(f32, f32)> {
        let measure = || {
            let face = Face::parse(&self.bytes, 0).ok()?;
            let bounds = face.glyph_bounding_box(GlyphId(u16::try_from(glyph).ok()?))?;
            let scale = |v| f32::from(v) / self.units_per_em;
            Some((scale(bounds.y_min), scale(bounds.y_max)))
        };
        match self.extents.lock() {
            Ok(mut cache) => *cache.entry(glyph).or_insert_with(measure),
            Err(_) => measure(),
        }
    }
}

/// Character of a TeX font: its glyph and the text it stands for.
#[derive(Debug, Clone, Default)]
pub(crate) struct EncodedGlyph {
    pub(crate) glyph: u16,
    pub(crate) text: String,
}

/// TeX font with metrics, addressed by 8-bit character codes.
#[derive(Debug)]
pub(crate) struct TexFont {
    tfm: Tfm,
    pub(crate) shape: TexFontShape,
}

#[derive(Debug)]
pub(crate) enum TexFontShape {
    Outline {
        font: Arc<OutlineFont>,
        glyphs: Vec<EncodedGlyph>,
    },
    Virtual(VirtualShape),
}

#[derive(Debug)]
pub(crate) struct VirtualShape {
    font: VirtualFont,
    /// Fonts of the virtual font by number, with their relative size.
    pub(crate) parts: BTreeMap<u32, (Arc<TexFont>, i32)>,
}

impl VirtualShape {
    /// Font selected at the start of every character.
    pub(crate) fn default_part(&self) -> Option<u32> {
        self.font.fonts.first().map(|font| font.number)
    }

    pub(crate) fn commands(&self, code: u32) -> Vec<VfCommand> {
        self.font
            .packet(code)
            .map(tfm::decode_packet)
            .unwrap_or_default()
    }
}

impl TexFont {
    /// Width of `code` in em, as pdfTeX rounds it for the `/Widths` of a font.
    pub(crate) fn pdf_width(&self, code: u32) -> f64 {
        const UNIT: i32 = 1 << 20;
        (f64::from(self.advance(code, UNIT)) / f64::from(UNIT) * 1e4).round() / 1e4
    }

    /// Advance width of `code` in DVI units for a font at `size` DVI units.
    pub(crate) fn advance(&self, code: u32, size: i32) -> i32 {
        self.tfm.advance(code, size).unwrap_or(0)
    }
}

/// Scales a virtual font dimension to `size` DVI units.
pub(crate) fn scale_dimension(fraction: i32, size: i32) -> i32 {
    tfm::scale(fraction, size)
}

/// Loaded font, with a warning if it is only a substitute.
#[derive(Debug)]
pub(crate) struct Loaded<T> {
    pub(crate) font: Arc<T>,
    pub(crate) warning: Option<String>,
}

impl<T> Clone for Loaded<T> {
    fn clone(&self) -> Self {
        Self {
            font: Arc::clone(&self.font),
            warning: self.warning.clone(),
        }
    }
}

type NativeKey = (String, u32, (u32, u32, u32));

/// Loads each font once and keeps the bytes that a PDF has to embed.
#[derive(Debug, Clone, Default)]
pub(crate) struct FontLoader {
    native: BTreeMap<NativeKey, Loaded<OutlineFont>>,
    tex: BTreeMap<String, Option<Loaded<TexFont>>>,
    /// Outlines shared by TeX fonts that only differ in their encoding.
    outlines: BTreeMap<(String, u32, u32), Option<SharedOutline>>,
    encodings: BTreeMap<String, Option<Arc<Vec<String>>>>,
    map: Option<Arc<FontMap>>,
    data: BTreeMap<ContentHash, Arc<[u8]>>,
}

type SharedOutline = (Arc<OutlineFont>, Option<Arc<ConvertedFont>>);

impl FontLoader {
    /// Returns the OpenType bytes of every loaded font.
    pub(crate) const fn data(&self) -> &BTreeMap<ContentHash, Arc<[u8]>> {
        &self.data
    }

    /// Loads face `index` of the OpenType file at `path`.
    ///
    /// The upper 16 bits of `index` select a 1-based named instance of a variable font (`fvar`),
    /// matching FreeType and XeTeX's XDV `define_native_font` encoding.
    pub(crate) fn load_native(
        &mut self,
        path: &str,
        index: u32,
        files: &mut dyn FontFiles,
    ) -> Loaded<OutlineFont> {
        self.load_native_with_transform(path, index, FontTransform::IDENTITY, files)
    }

    /// Loads face `index` of the OpenType file at `path` with optional artificial slant, stretch,
    /// and emboldening factors.
    pub(crate) fn load_native_with_transform(
        &mut self,
        path: &str,
        index: u32,
        transform: FontTransform,
        files: &mut dyn FontFiles,
    ) -> Loaded<OutlineFont> {
        let (collection_index, instance_index) = split_face_index(index);
        let key = (path.to_owned(), index, transform.cache_key());
        if let Some(found) = self.native.get(&key) {
            return found.clone();
        }
        let font = files
            .read_path(path)
            .ok_or_else(|| "the file cannot be read".to_owned())
            .and_then(|bytes| {
                let mut first_glyph = 0;
                let bytes = if bytes.starts_with(b"ttcf") {
                    opentype::from_collection(&bytes, collection_index)
                        .ok_or("the font collection is damaged")?
                        .into()
                } else if bytes.starts_with(b"%!") || bytes.starts_with(&[0x80, 1]) {
                    let converted = opentype::from_type1(&bytes, transform.slant, transform.extend)
                        .ok_or("the Type 1 font is damaged")?;
                    first_glyph = converted.first_glyph;
                    converted.bytes.into()
                } else {
                    bytes
                };
                let variation =
                    instance_index.and_then(|instance| resolve_named_instance(&bytes, instance));
                let font = OutlineFont::new_with_options(bytes, path, variation, transform)?;
                Ok(OutlineFont {
                    first_glyph,
                    ..font
                })
            });
        let loaded = match font {
            Ok(font) => Loaded {
                font: Arc::new(font),
                warning: None,
            },
            Err(reason) => Loaded {
                font: self.substitute(path),
                warning: Some(format!(
                    "font `{path}` cannot be embedded because {reason}; its text is unreadable"
                )),
            },
        };
        self.remember(&loaded.font);
        self.native.insert(key, loaded.clone());
        loaded
    }

    /// Loads a TeX font by name, or returns `None` when its metrics are missing.
    pub(crate) fn load_tex(
        &mut self,
        name: &str,
        files: &mut dyn FontFiles,
    ) -> Option<Loaded<TexFont>> {
        self.load_tex_nested(name, files, 0)
    }

    /// Loads the metrics of `name` with the outlines of `entry`. If it names no file, or if that is
    /// missing, another font is used.
    pub(crate) fn load_mapped(
        &mut self,
        name: &str,
        entry: &MapEntry,
        files: &mut dyn FontFiles,
    ) -> Option<Loaded<TexFont>> {
        if !entry.font_file.is_empty()
            && let Some(shape) = self.load_outline_shape(entry, files)
            && let Some(tfm) = files.find(&format!("{name}.tfm"))
        {
            let font = Arc::new(TexFont {
                tfm: Tfm::parse(&tfm)?,
                shape,
            });
            return Some(Loaded {
                font,
                warning: None,
            });
        }
        self.load_tex(name, files)
    }

    fn load_tex_nested(
        &mut self,
        name: &str,
        files: &mut dyn FontFiles,
        depth: usize,
    ) -> Option<Loaded<TexFont>> {
        if let Some(found) = self.tex.get(name) {
            return found.clone();
        }
        if depth > MAX_VIRTUAL_DEPTH {
            return None;
        }
        let tfm = files
            .find(&format!("{name}.tfm"))
            .and_then(|bytes| Tfm::parse(&bytes));
        let loaded = tfm.map(|tfm| {
            let (shape, warning) = self.load_shape(name, files, depth);
            Loaded {
                font: Arc::new(TexFont { tfm, shape }),
                warning,
            }
        });
        self.tex.insert(name.to_owned(), loaded.clone());
        loaded
    }

    fn load_shape(
        &mut self,
        name: &str,
        files: &mut dyn FontFiles,
        depth: usize,
    ) -> (TexFontShape, Option<String>) {
        let entry = self.font_map(files).get(name).cloned();
        if entry.is_none()
            && let Some(bytes) = files.find(&format!("{name}.vf"))
            && let Some(font) = VirtualFont::parse(&bytes)
        {
            let mut parts = BTreeMap::new();
            let mut warning = None;
            for part in &font.fonts {
                match self.load_tex_nested(&part.name, files, depth + 1) {
                    Some(loaded) => {
                        warning = warning.or(loaded.warning);
                        parts.insert(part.number, (loaded.font, part.scale));
                    }
                    None => {
                        warning = Some(format!(
                            "font `{}`, which `{name}` is made of, was not found; its characters are missing",
                            part.name
                        ));
                    }
                }
            }
            let shape = VirtualShape { font, parts };
            return (TexFontShape::Virtual(shape), warning);
        }

        let entry = entry.unwrap_or_else(|| MapEntry {
            font_file: format!("{name}.pfb"),
            encoding_file: None,
            slant: 0.0,
            extend: 1.0,
        });
        if let Some(shape) = self.load_outline_shape(&entry, files) {
            return (shape, None);
        }
        let picture = MapEntry {
            font_file: format!("{name}.{PICTURE_RESOLUTION}pk"),
            ..entry
        };
        if let Some(shape) = self.load_outline_shape(&picture, files) {
            return (shape, None);
        }
        let font = self.substitute(name);
        self.remember(&font);
        let glyphs = encode_by_unicode(&font);
        (
            TexFontShape::Outline { font, glyphs },
            Some(format!(
                "no outlines were found for font `{name}`; its text is drawn in a substitute font{}",
                missing_font_hint(name)
            )),
        )
    }

    fn load_outline_shape(
        &mut self,
        entry: &MapEntry,
        files: &mut dyn FontFiles,
    ) -> Option<TexFontShape> {
        let names = match &entry.encoding_file {
            Some(file) => Some(self.encoding(file, files)?),
            None => None,
        };
        let (font, converted) = self.outline(entry, files)?;
        let glyphs = match &converted {
            Some(converted) => encode_type1(converted, names.as_deref()),
            None => match names {
                Some(names) => encode_sfnt(&font, &names),
                None => encode_by_unicode(&font),
            },
        };
        Some(TexFontShape::Outline { font, glyphs })
    }

    fn outline(&mut self, entry: &MapEntry, files: &mut dyn FontFiles) -> Option<SharedOutline> {
        let key = (
            entry.font_file.clone(),
            entry.slant.to_bits(),
            entry.extend.to_bits(),
        );
        if let Some(found) = self.outlines.get(&key) {
            return found.clone();
        }
        let name = Path::new(&entry.font_file)
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
        let shared = files.find(&entry.font_file).and_then(|bytes| {
            if Face::parse(&bytes, 0).is_ok() {
                let font = OutlineFont::new(bytes, &name).ok()?;
                return Some((Arc::new(font), None));
            }
            let mut converted = if pk::is_pk(&bytes) {
                opentype::from_pk(&bytes, &name)?
            } else {
                opentype::from_type1(&bytes, entry.slant, entry.extend)?
            };
            let bytes = std::mem::take(&mut converted.bytes);
            let font = OutlineFont::new(bytes.into(), &name).ok()?;
            Some((Arc::new(font), Some(Arc::new(converted))))
        });
        if let Some((font, _)) = &shared {
            self.remember(font);
        }
        self.outlines.insert(key, shared.clone());
        shared
    }

    fn encoding(&mut self, file: &str, files: &mut dyn FontFiles) -> Option<Arc<Vec<String>>> {
        self.encodings
            .entry(file.to_owned())
            .or_insert_with(|| {
                let bytes = files.find(file)?;
                map::parse_encoding(&String::from_utf8_lossy(&bytes)).map(Arc::new)
            })
            .clone()
    }

    fn font_map(&mut self, files: &mut dyn FontFiles) -> Arc<FontMap> {
        let map = self.map.get_or_insert_with(|| {
            let text = files.find(FONT_MAP);
            let text = text.as_deref().map(String::from_utf8_lossy);
            Arc::new(FontMap::parse(text.as_deref().unwrap_or_default()))
        });
        Arc::clone(map)
    }

    /// Returns the built-in serif font under the name of a font that could not be loaded.
    fn substitute(&self, name: &str) -> Arc<OutlineFont> {
        let bytes = builtin_font_bytes(FontSlot::SerifRegular);
        let descriptor = FontDescriptor {
            family_name: name.to_owned(),
            postscript_name: name.to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(&bytes),
            units_per_em: 1000,
        };
        let units_per_em = Face::parse(&bytes, 0).map_or(1000, |face| face.units_per_em());
        Arc::new(OutlineFont {
            descriptor: FontDescriptor {
                units_per_em,
                ..descriptor
            },
            units_per_em: f32::from(units_per_em),
            first_glyph: 0,
            variation: None,
            transform: FontTransform::IDENTITY,
            bytes,
            extents: Mutex::new(HashMap::new()),
        })
    }

    fn remember(&mut self, font: &OutlineFont) {
        self.data
            .entry(font.descriptor.content_hash)
            .or_insert_with(|| Arc::clone(&font.bytes));
    }
}

/// Text for a PostScript glyph name, or an empty string for pieces such as extensible brackets.
fn glyph_text(name: &str) -> String {
    agl::name_to_chars(name).collect()
}

fn encode_type1(font: &ConvertedFont, names: Option<&Vec<String>>) -> Vec<EncodedGlyph> {
    let Some(names) = names else {
        return font
            .encoding
            .iter()
            .map(|&glyph| EncodedGlyph {
                glyph,
                text: glyph_text(&font.glyph_names[usize::from(glyph)]),
            })
            .collect();
    };
    let by_name: HashMap<&str, u16> = font
        .glyph_names
        .iter()
        .zip(0u16..)
        .map(|(name, glyph)| (name.as_str(), glyph))
        .collect();
    names
        .iter()
        .map(|name| EncodedGlyph {
            glyph: by_name.get(name.as_str()).copied().unwrap_or(0),
            text: glyph_text(name),
        })
        .collect()
}

fn encode_sfnt(font: &OutlineFont, names: &[String]) -> Vec<EncodedGlyph> {
    let Ok(face) = Face::parse(&font.bytes, 0) else {
        return Vec::new();
    };
    names
        .iter()
        .map(|name| {
            let by_char = || face.glyph_index(agl::name_to_char(name)?);
            EncodedGlyph {
                glyph: face
                    .glyph_index_by_name(name)
                    .or_else(by_char)
                    .map_or(0, |glyph| glyph.0),
                text: glyph_text(name),
            }
        })
        .collect()
}

/// Names the package to install for European Computer Modern, the usual font without outlines.
fn missing_font_hint(name: &str) -> &'static str {
    let is_ec = name.starts_with("ec") || name.starts_with("tc");
    if is_ec && name.ends_with("00") {
        " (install the `cm-super` package)"
    } else {
        ""
    }
}

/// Treats printable ASCII codes as Unicode, which holds for most TeX text fonts. Other codes differ
/// between encodings and get the missing glyph rather than a wrong letter.
fn encode_by_unicode(font: &OutlineFont) -> Vec<EncodedGlyph> {
    let Ok(face) = Face::parse(&font.bytes, 0) else {
        return Vec::new();
    };
    (0..=255u8)
        .map(|code| {
            let ch = char::from(code);
            if !matches!(ch, ' '..='~') {
                return EncodedGlyph::default();
            }
            EncodedGlyph {
                glyph: face.glyph_index(ch).map_or(0, |glyph| glyph.0),
                text: ch.to_string(),
            }
        })
        .collect()
}
