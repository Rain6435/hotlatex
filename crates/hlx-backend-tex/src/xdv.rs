//! Streaming DVI and XeTeX XDV-to-[`PageScene`] translator.
//!
//! Emits a complete, validated [`PageScene`] immediately upon encountering each `EOP` (`140`)
//! opcode without waiting for `POST` (`248`) or EOF.

use std::collections::BTreeMap;
use std::sync::Arc;

use hlx_ps::Layer;
use hlx_scene::{
    Color, ContentHash, DocumentProperties, FillRule, FillStyle, FontDescriptor, FontId, FontStyle,
    GlyphRun, ImageDescriptor, ImageFormat, ImageItem, PageScene, PathCmd, PathItem, Point,
    PositionedGlyph, Rect, ResourceRegistry, SceneKind, Size, Transform2D,
};
use hlx_vfs::Vfs;

use crate::asset_resolver::TexAssetResolver;
use crate::document::{DocumentRecord, has_unknown_action};
use crate::dvips::{
    Content, Draw, Mark, OpenBookmarks, PageProgram, Prologue, change_of, read_note, unchanged,
};
use crate::error::TexBridgeError;
use crate::fonts::{OutlineFont, TexFont, TexFontShape, VfCommand, VirtualShape, scale_dimension};
use crate::graphics::{PageGraphics, XdvWarning, scene_matrix};
use crate::media::probe_media;
use crate::pdf_objects::{Entries, Pictures, find_entry, parse_entries};
use crate::postscript::{FigureSpecial, Placement, PsCommand, parse_command};
use crate::specials::{
    DestY, DestinationTable, dim_option, number_option, parse_color_spec, parse_dest,
    parse_image_args, parse_link_border, parse_link_target, parse_numbers, parse_pdf_color,
    parse_tex_dim_pt, parse_transform_options, rotation, split_command,
};
use crate::unsupported;
use crate::xdv_page::SpecialsAhead;

/// DVI/XDV scaled point conversion fallback (72.0 / 72.27 pt per TeX pt = 1/65536 sp).
const DEFAULT_DVI_TO_PT: f64 = 72.0 / (72.27 * 65536.0);

/// Default page origin offset in points (`1 in = 72 pt` in standard DVI).
const DEFAULT_ORIGIN_PT: (f64, f64) = (72.0, 72.0);

/// Of files from TeX itself, which are for `dvips`. XeTeX counts on from five.
const DVI_VERSION: u8 = 2;

/// Identity matrix in PDF operand order.
const IDENTITY_MATRIX: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// XDV native font flag bits.
pub const XDV_FLAG_COLORED: u16 = 0x0200;
/// XDV native font extend factor flag.
pub const XDV_FLAG_EXTEND: u16 = 0x0400;
/// XDV native font slant factor flag.
pub const XDV_FLAG_SLANT: u16 = 0x0800;
/// XDV native font embolden factor flag.
pub const XDV_FLAG_EMBOLDEN: u16 = 0x1000;

/// Metadata cached per DVI/XDV font number.
#[derive(Debug, Clone)]
struct FontDef {
    face: FontFace,
    /// Size in DVI units.
    size_dvi: i32,
    size_pt: f32,
    color: Option<Color>,
}

/// Where the glyphs of a font come from.
#[derive(Debug, Clone)]
enum FontFace {
    /// Only the name is known, because the translator runs without a resolver.
    Named(FontId),
    Native(FontId, Arc<OutlineFont>),
    Tex(Arc<TexFont>),
}

/// Virtual font characters may use other virtual fonts; deeper nesting than this is a cycle.
const MAX_VIRTUAL_DEPTH: usize = 8;

/// Approximate height above and depth below the baseline of ordinary text, in em.
const TEXT_EXTENT: (f64, f64) = (0.8, 0.2);

/// Graphics/position register state saved by `PUSH` (`141`) and restored by `POP` (`142`).
#[derive(Debug, Clone, Copy, Default)]
struct DviRegisters {
    h: i64,
    v: i64,
    w: i64,
    x: i64,
    y: i64,
    z: i64,
}

/// Streaming byte-chunked DVI/XDV translator producing [`PageScene`]s incrementally on `EOP`.
#[derive(Debug, Clone)]
pub struct XdvTranslator {
    buf: Vec<u8>,
    cursor: usize,
    stream_base_offset: usize,
    xdv_version: u8,
    dvi_to_pt: f64,
    origin_pt: (f64, f64),
    default_page_size: Size,
    current_page_size: Size,
    in_page: bool,
    page_counter: u32,
    regs: DviRegisters,
    stack: Vec<DviRegisters>,
    current_font: Option<u32>,
    fonts: BTreeMap<u32, FontDef>,
    gfx: PageGraphics,
    /// What was read ahead of a form while the page is not complete.
    ahead: SpecialsAhead,
    destinations: DestinationTable,
    document: DocumentRecord,
    /// Size and bounding box of the figure that `psfig` announced.
    tex_figure: Option<[f64; 6]>,
    /// Of the DVI file, in thousandths.
    magnification: u32,
    prologue: Prologue,
    /// Set on pages that have to run as a program. Nothing is drawn until its end.
    program: Option<PageProgram>,
    open_bookmarks: OpenBookmarks,
    /// The colour in which the page begins.
    page_color: Color,
    saw_preamble: bool,
    saw_post: bool,
}

impl Default for XdvTranslator {
    fn default() -> Self {
        Self::new(Size::US_LETTER, DEFAULT_ORIGIN_PT)
    }
}

impl XdvTranslator {
    /// Creates a new streaming translator with the given default page size and TeX origin offset.
    #[must_use]
    pub fn new(default_page_size: Size, origin_pt: (f64, f64)) -> Self {
        Self {
            buf: Vec::new(),
            cursor: 0,
            stream_base_offset: 0,
            xdv_version: 0,
            dvi_to_pt: DEFAULT_DVI_TO_PT,
            origin_pt,
            default_page_size,
            current_page_size: default_page_size,
            in_page: false,
            page_counter: 0,
            regs: DviRegisters::default(),
            stack: Vec::new(),
            current_font: None,
            fonts: BTreeMap::new(),
            gfx: PageGraphics::new(),
            ahead: SpecialsAhead::default(),
            destinations: DestinationTable::new(),
            document: DocumentRecord::default(),
            tex_figure: None,
            magnification: 1000,
            prologue: Prologue::default(),
            program: None,
            open_bookmarks: OpenBookmarks::default(),
            page_color: Color::BLACK,
            saw_preamble: false,
            saw_post: false,
        }
    }

    /// Resets the translator state for a fresh worker stream.
    pub fn reset(&mut self) {
        *self = Self::new(self.default_page_size, self.origin_pt);
    }

    /// Returns the number of pages emitted so far.
    #[must_use]
    pub const fn pages_emitted(&self) -> u32 {
        self.page_counter
    }

    /// Returns the detected DVI/XDV format version (e.g., `2`, `5`, `6`, `7`), or `0` before the
    /// preamble has been parsed.
    #[must_use]
    pub const fn version(&self) -> u8 {
        self.xdv_version
    }

    /// Returns the named destinations (`pdf:dest`) seen so far.
    ///
    /// Emitted pages keep [`hlx_scene::LinkTarget::NamedDest`] links, because a destination may be
    /// defined on a later page; pass this table to [`crate::resolve_named_links`] once the run has
    /// finished.
    #[must_use]
    pub const fn destinations(&self) -> &DestinationTable {
        &self.destinations
    }

    /// Returns the bookmarks, document information, page labels and named destinations seen so far.
    #[must_use]
    pub fn document_properties(&self) -> Arc<DocumentProperties> {
        self.document
            .properties(&self.destinations, &Arc::default())
    }

    pub(crate) const fn document(&self) -> &DocumentRecord {
        &self.document
    }

    /// Returns the non-fatal problems found in specials so far, in stream order.
    #[must_use]
    pub fn warnings(&self) -> &[XdvWarning] {
        self.gfx.warnings()
    }

    /// Returns `true` if a `POST` opcode has been consumed.
    #[must_use]
    pub const fn saw_post(&self) -> bool {
        self.saw_post
    }

    /// Feeds an arbitrary chunk of XDV bytes into the translator and returns every complete
    /// [`PageScene`] finished by an `EOP` opcode in this chunk.
    pub fn push_bytes(
        &mut self,
        bytes: &[u8],
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
    ) -> Result<Vec<PageScene>, TexBridgeError> {
        self.push_bytes_with_resolver(bytes, resources, vfs, None)
    }

    /// Feeds an arbitrary chunk of XDV bytes into the translator using `resolver` (when supplied)
    /// to resolve bundled/system figures across all 3 tiers.
    pub fn push_bytes_with_resolver(
        &mut self,
        bytes: &[u8],
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        mut resolver: Option<&mut TexAssetResolver>,
    ) -> Result<Vec<PageScene>, TexBridgeError> {
        self.buf.extend_from_slice(bytes);
        let mut emitted = Vec::new();

        loop {
            if self.cursor >= self.buf.len() {
                break;
            }
            let saved_cursor = self.cursor;
            let op_offset = self.stream_base_offset + saved_cursor;
            match self.step_opcode(op_offset, resources, vfs, resolver.as_deref_mut()) {
                Ok(StepOutcome::Continue) => {}
                Ok(StepOutcome::NeedMore) => {
                    self.cursor = saved_cursor;
                    break;
                }
                Ok(StepOutcome::EmittedPage(page)) => {
                    emitted.push(page);
                }
                Ok(StepOutcome::Post) => {
                    self.saw_post = true;
                    break;
                }
                Err(err) => {
                    self.cursor = saved_cursor;
                    return Err(err);
                }
            }
        }

        // Compact already-consumed bytes to keep memory bounded on long streams.
        if self.cursor > 0 && (self.cursor == self.buf.len() || self.cursor >= 4096) {
            self.stream_base_offset = self.stream_base_offset.saturating_add(self.cursor);
            self.buf.drain(0..self.cursor);
            self.cursor = 0;
        }

        Ok(emitted)
    }

    /// Signals EOF on the stream and errors if an incomplete opcode remains buffered.
    pub fn finish(&self) -> Result<(), TexBridgeError> {
        if self.saw_post {
            return Ok(());
        }
        let remaining = self.buf.len().saturating_sub(self.cursor);
        if remaining > 0 {
            return Err(TexBridgeError::XdvParse {
                offset: self.stream_base_offset + self.cursor,
                message: format!("truncated opcode ({remaining} trailing bytes)"),
            });
        }
        Ok(())
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.cursor)
    }

    fn take_u8(&mut self) -> Option<u8> {
        let byte = *self.buf.get(self.cursor)?;
        self.cursor += 1;
        Some(byte)
    }

    fn take_bytes(&mut self, len: usize) -> Option<&[u8]> {
        let end = self.cursor.checked_add(len)?;
        if end > self.buf.len() {
            return None;
        }
        let slice = &self.buf[self.cursor..end];
        self.cursor = end;
        Some(slice)
    }

    fn take_u16_be(&mut self) -> Option<u16> {
        let b = self.take_bytes(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    fn take_i16_be(&mut self) -> Option<i16> {
        let b = self.take_bytes(2)?;
        Some(i16::from_be_bytes([b[0], b[1]]))
    }

    fn take_u32_be(&mut self) -> Option<u32> {
        let b = self.take_bytes(4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn take_i32_be(&mut self) -> Option<i32> {
        let b = self.take_bytes(4)?;
        Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn take_uint_be(&mut self, len: usize) -> Option<u32> {
        let bytes = self.take_bytes(len)?;
        let mut val = 0u32;
        for &byte in bytes {
            val = (val << 8) | u32::from(byte);
        }
        Some(val)
    }

    fn take_int_be(&mut self, len: usize) -> Option<i32> {
        let bytes = self.take_bytes(len)?;
        if bytes.is_empty() {
            return Some(0);
        }
        let sign_extend = (bytes[0] & 0x80) != 0;
        let mut val = if sign_extend { -1i64 } else { 0i64 };
        for &byte in bytes {
            val = (val << 8) | i64::from(byte);
        }
        Some(val as i32)
    }

    fn active_font_color(&self) -> Color {
        if let Some(fnum) = self.current_font
            && let Some(def) = self.fonts.get(&fnum)
            && let Some(c) = def.color
        {
            return c;
        }
        self.gfx.fill_color()
    }

    fn ensure_active_font(
        &mut self,
        resources: &mut ResourceRegistry,
    ) -> Result<FontDef, TexBridgeError> {
        if let Some(fnum) = self.current_font
            && let Some(def) = self.fonts.get(&fnum)
        {
            return Ok(def.clone());
        }
        let desc = FontDescriptor {
            family_name: "Default".to_owned(),
            postscript_name: "Default".to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"hlx-xdv-default-font"),
            units_per_em: 1000,
        };
        let def = FontDef {
            face: FontFace::Named(resources.register_font(desc)?),
            size_dvi: (10.0 / self.dvi_to_pt).round() as i32,
            size_pt: 10.0,
            color: None,
        };
        self.fonts.insert(0, def.clone());
        self.current_font = Some(0);
        Ok(def)
    }

    /// Absolute page position of DVI coordinates `(h, v)`.
    fn page_point(&self, h: i64, v: i64) -> Point {
        Point {
            x: canonicalize_zero((h as f64) * self.dvi_to_pt + self.origin_pt.0),
            y: canonicalize_zero((v as f64) * self.dvi_to_pt + self.origin_pt.1),
        }
    }

    /// Absolute page position of the current DVI cursor.
    fn cursor_point(&self) -> Point {
        self.page_point(self.regs.h, self.regs.v)
    }

    /// Position of the current DVI cursor inside the innermost open graphics group.
    fn scene_cursor(&self) -> Point {
        self.gfx.place(self.cursor_point())
    }

    fn step_opcode(
        &mut self,
        op_offset: usize,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<StepOutcome, TexBridgeError> {
        let Some(op) = self.take_u8() else {
            return Ok(StepOutcome::NeedMore);
        };

        match op {
            // set_char_0..=set_char_127
            0..=127 => {
                self.emit_single_char(u32::from(op), true, resources)?;
                Ok(StepOutcome::Continue)
            }
            // set1..=set4
            128..=131 => {
                let len = usize::from(op - 127);
                let Some(ch) = self.take_uint_be(len) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.emit_single_char(ch, true, resources)?;
                Ok(StepOutcome::Continue)
            }
            // set_rule / put_rule
            132 | 137 => {
                let advance = op == 132;
                let (Some(height_dvi), Some(width_dvi)) = (self.take_i32_be(), self.take_i32_be())
                else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.emit_rule(height_dvi, width_dvi)?;
                if advance {
                    self.regs.h = self.regs.h.saturating_add(i64::from(width_dvi));
                }
                Ok(StepOutcome::Continue)
            }
            // put1..=put4
            133..=136 => {
                let len = usize::from(op - 132);
                let Some(ch) = self.take_uint_be(len) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.emit_single_char(ch, false, resources)?;
                Ok(StepOutcome::Continue)
            }
            // nop
            138 => Ok(StepOutcome::Continue),
            // bop
            139 => {
                if self.remaining() < 44 {
                    return Ok(StepOutcome::NeedMore);
                }
                let _ = self.take_bytes(44);
                if self.xdv_version == DVI_VERSION {
                    let rest = self.buf.get(self.cursor..).unwrap_or_default();
                    if !self.ahead.read(rest, self.xdv_version) {
                        return Ok(StepOutcome::NeedMore);
                    }
                    let ahead = std::mem::take(&mut self.ahead);
                    self.begin_program(&ahead.specials, vfs.zip(resolver));
                }
                self.in_page = true;
                self.regs = DviRegisters::default();
                self.stack.clear();
                self.current_page_size = self.default_page_size;
                self.gfx
                    .begin_page(self.page_counter, self.current_page_size);
                self.page_color = self.gfx.fill_color();
                Ok(StepOutcome::Continue)
            }
            // eop
            140 => {
                if !self.in_page {
                    return Err(TexBridgeError::XdvParse {
                        offset: op_offset,
                        message: "EOP encountered without matching BOP".to_owned(),
                    });
                }
                if let Some(program) = self.program.take() {
                    self.run_program(program, resources, vfs.zip(resolver))?;
                }
                self.in_page = false;
                let page_index = self.page_counter;
                self.page_counter = self.page_counter.saturating_add(1);
                let items = self.gfx.end_page();
                let size = self.current_page_size;
                let (items, size) =
                    self.gfx
                        .turn_page(items, size, page_index, &mut self.destinations);
                let page = PageScene::new(page_index, size, items, resources)?;
                Ok(StepOutcome::EmittedPage(page))
            }
            // push
            141 => {
                self.stack.push(self.regs);
                Ok(StepOutcome::Continue)
            }
            // pop
            142 => {
                if let Some(saved) = self.stack.pop() {
                    self.regs = saved;
                }
                Ok(StepOutcome::Continue)
            }
            // right1..=right4
            143..=146 => {
                let Some(b) = self.take_int_be(usize::from(op - 142)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.h = self.regs.h.saturating_add(i64::from(b));
                Ok(StepOutcome::Continue)
            }
            // w0
            147 => {
                self.regs.h = self.regs.h.saturating_add(self.regs.w);
                Ok(StepOutcome::Continue)
            }
            // w1..=w4
            148..=151 => {
                let Some(b) = self.take_int_be(usize::from(op - 147)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.w = i64::from(b);
                self.regs.h = self.regs.h.saturating_add(self.regs.w);
                Ok(StepOutcome::Continue)
            }
            // x0
            152 => {
                self.regs.h = self.regs.h.saturating_add(self.regs.x);
                Ok(StepOutcome::Continue)
            }
            // x1..=x4
            153..=156 => {
                let Some(b) = self.take_int_be(usize::from(op - 152)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.x = i64::from(b);
                self.regs.h = self.regs.h.saturating_add(self.regs.x);
                Ok(StepOutcome::Continue)
            }
            // down1..=down4
            157..=160 => {
                let Some(a) = self.take_int_be(usize::from(op - 156)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.v = self.regs.v.saturating_add(i64::from(a));
                Ok(StepOutcome::Continue)
            }
            // y0
            161 => {
                self.regs.v = self.regs.v.saturating_add(self.regs.y);
                Ok(StepOutcome::Continue)
            }
            // y1..=y4
            162..=165 => {
                let Some(a) = self.take_int_be(usize::from(op - 161)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.y = i64::from(a);
                self.regs.v = self.regs.v.saturating_add(self.regs.y);
                Ok(StepOutcome::Continue)
            }
            // z0
            166 => {
                self.regs.v = self.regs.v.saturating_add(self.regs.z);
                Ok(StepOutcome::Continue)
            }
            // z1..=z4
            167..=170 => {
                let Some(a) = self.take_int_be(usize::from(op - 166)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.regs.z = i64::from(a);
                self.regs.v = self.regs.v.saturating_add(self.regs.z);
                Ok(StepOutcome::Continue)
            }
            // fnt_num_0..=fnt_num_63
            171..=234 => {
                self.current_font = Some(u32::from(op - 171));
                Ok(StepOutcome::Continue)
            }
            // fnt1..=fnt4
            235..=238 => {
                let Some(fnum) = self.take_uint_be(usize::from(op - 234)) else {
                    return Ok(StepOutcome::NeedMore);
                };
                self.current_font = Some(fnum);
                Ok(StepOutcome::Continue)
            }
            // xxx1..=xxx4 (specials)
            239..=242 => {
                let len_bytes = usize::from(op - 238);
                let Some(k) = self.take_uint_be(len_bytes) else {
                    return Ok(StepOutcome::NeedMore);
                };
                let Some(payload) = self.take_bytes(k as usize) else {
                    return Ok(StepOutcome::NeedMore);
                };
                let special = String::from_utf8_lossy(payload).into_owned();
                if self.gfx.needs_outlook(&special) {
                    // PGF names the graphics states of a form only after it.
                    let rest = self.buf.get(self.cursor..).unwrap_or_default();
                    if !self.ahead.read(rest, self.xdv_version) {
                        return Ok(StepOutcome::NeedMore);
                    }
                    let ahead = std::mem::take(&mut self.ahead);
                    self.gfx.set_outlook(&ahead.specials);
                }
                self.handle_special(&special, resources, vfs, resolver)?;
                Ok(StepOutcome::Continue)
            }
            // fnt_def1..=fnt_def4
            243..=246 => {
                let len = usize::from(op - 242);
                let Some(fnum) = self.take_uint_be(len) else {
                    return Ok(StepOutcome::NeedMore);
                };
                if self.remaining() < 14 {
                    return Ok(StepOutcome::NeedMore);
                }
                let _checksum = self.take_u32_be();
                let Some(scale) = self.take_u32_be() else {
                    return Ok(StepOutcome::NeedMore);
                };
                let _design = self.take_u32_be();
                let (Some(area_len), Some(name_len)) = (self.take_u8(), self.take_u8()) else {
                    return Ok(StepOutcome::NeedMore);
                };
                let total_len = usize::from(area_len) + usize::from(name_len);
                let Some(raw_name) = self.take_bytes(total_len) else {
                    return Ok(StepOutcome::NeedMore);
                };
                let full_name = String::from_utf8_lossy(raw_name).into_owned();
                let size_dvi = i32::try_from(scale).unwrap_or(i32::MAX);
                let size_pt = (f64::from(size_dvi) * self.dvi_to_pt).max(0.1) as f32;
                let face = self.load_tex_font(&full_name, resources, vfs, resolver)?;
                self.fonts.insert(
                    fnum,
                    FontDef {
                        face,
                        size_dvi,
                        size_pt,
                        color: None,
                    },
                );
                Ok(StepOutcome::Continue)
            }
            // pre
            247 => {
                if self.remaining() < 14 {
                    return Ok(StepOutcome::NeedMore);
                }
                let Some(version) = self.take_u8() else {
                    return Ok(StepOutcome::NeedMore);
                };
                if !matches!(version, 2 | 5 | 6 | 7) {
                    return Err(TexBridgeError::XdvParse {
                        offset: op_offset,
                        message: format!("unsupported DVI/XDV version {version}"),
                    });
                }
                let (Some(num), Some(den), Some(mag)) =
                    (self.take_u32_be(), self.take_u32_be(), self.take_u32_be())
                else {
                    return Ok(StepOutcome::NeedMore);
                };
                let Some(comment_len) = self.take_u8() else {
                    return Ok(StepOutcome::NeedMore);
                };
                if self.remaining() < usize::from(comment_len) {
                    return Ok(StepOutcome::NeedMore);
                }
                let _ = self.take_bytes(usize::from(comment_len));
                if den == 0 || num == 0 || mag == 0 {
                    return Err(TexBridgeError::XdvParse {
                        offset: op_offset,
                        message: "preamble num/den/mag must be non-zero".to_owned(),
                    });
                }
                self.xdv_version = version;
                self.magnification = mag;
                if version == DVI_VERSION && self.default_page_size == Size::US_LETTER {
                    self.default_page_size = Size::A4;
                }
                // (num / den) * (mag / 1000) gives units of 1e-7 m per DVI unit.
                let dvi_meters = (f64::from(num) / f64::from(den)) * (f64::from(mag) / 1000.0);
                self.dvi_to_pt = dvi_meters * 1e-7 * (72.0 / 0.0254);
                self.saw_preamble = true;
                Ok(StepOutcome::Continue)
            }
            // post
            248 => Ok(StepOutcome::Post),
            // post_post
            249 => Ok(StepOutcome::Post),
            // begin_reflect (XDV/eTeX directional marker — ignored for LTR layout)
            250 => Ok(StepOutcome::Continue),
            // XDV_PIC_FILE (251)
            251 => self.parse_xdv_pic_file(resources, vfs, resolver),
            // XDV_DEFINE_NATIVE_FONT (252)
            252 => self.parse_xdv_native_font(resources, vfs, resolver),
            // XDV_GLYPH_ARRAY (253)
            253 => self.parse_xdv_glyph_array(resources),
            // XDV_GLYPH_STRING (v5) / XDV_TEXT_AND_GLYPHS (v6/v7) (254)
            254 => {
                if self.xdv_version >= 6 {
                    self.parse_xdv_text_and_glyphs(resources)
                } else {
                    self.parse_xdv_glyph_string_v5(resources)
                }
            }
            // XDV_DIR (255)
            255 => {
                if self.remaining() < 1 {
                    return Ok(StepOutcome::NeedMore);
                }
                let _ = self.take_u8();
                Ok(StepOutcome::Continue)
            }
        }
    }

    /// Loads the TeX font `name`; without a resolver only its name is recorded.
    fn load_tex_font(
        &mut self,
        name: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<FontFace, TexBridgeError> {
        if let Some(vfs) = vfs
            && let Some(resolver) = resolver
        {
            if let Some(loaded) = resolver.load_tex_font(name, vfs) {
                if let Some(warning) = loaded.warning {
                    self.gfx.warn(warning);
                }
                return Ok(FontFace::Tex(loaded.font));
            }
            self.gfx.warn(format!(
                "metrics of font `{name}` were not found; its text is misplaced"
            ));
            let loaded = resolver.load_native_font(name, 0, vfs);
            let font_id = resources.register_font(loaded.font.descriptor.clone())?;
            return Ok(FontFace::Named(font_id));
        }
        let desc = FontDescriptor {
            family_name: name.to_owned(),
            postscript_name: name.to_owned(),
            style: infer_font_style(name),
            weight: infer_font_weight(name),
            content_hash: ContentHash::hash_bytes(name.as_bytes()),
            units_per_em: 1000,
        };
        Ok(FontFace::Named(resources.register_font(desc)?))
    }

    /// Draws a filled rectangle whose lower-left corner is at the cursor.
    fn emit_rule(&mut self, height_dvi: i32, width_dvi: i32) -> Result<(), TexBridgeError> {
        if width_dvi <= 0 || height_dvi <= 0 {
            return Ok(());
        }
        if self.set_aside(|| Content::Rule {
            height: height_dvi,
            width: width_dvi,
        }) {
            return Ok(());
        }
        let origin = self.scene_cursor();
        let w_pt = (f64::from(width_dvi)) * self.dvi_to_pt;
        let h_pt = (f64::from(height_dvi)) * self.dvi_to_pt;
        let rect = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - h_pt),
            canonicalize_zero(w_pt),
            canonicalize_zero(h_pt),
        )?;
        let path = PathItem {
            commands: vec![
                PathCmd::MoveTo(Point {
                    x: rect.x,
                    y: rect.y,
                }),
                PathCmd::LineTo(Point {
                    x: rect.max_x(),
                    y: rect.y,
                }),
                PathCmd::LineTo(Point {
                    x: rect.max_x(),
                    y: rect.max_y(),
                }),
                PathCmd::LineTo(Point {
                    x: rect.x,
                    y: rect.max_y(),
                }),
                PathCmd::Close,
            ],
            fill: Some(FillStyle {
                color: self.gfx.fill_color(),
                rule: FillRule::NonZero,
            }),
            stroke: None,
        };
        self.gfx.push(rect, SceneKind::Path(path));
        Ok(())
    }

    fn emit_single_char(
        &mut self,
        ch: u32,
        advance: bool,
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        let def = self.ensure_active_font(resources)?;
        let advance_dvi = match &def.face {
            FontFace::Tex(font) => {
                self.draw_tex_char(font, def.size_dvi, ch, resources, 0)?;
                font.advance(ch, def.size_dvi)
            }
            FontFace::Named(font_id) | FontFace::Native(font_id, _) => {
                let advance_dvi = def.size_dvi / 2;
                let text = char::from_u32(ch).map(String::from).unwrap_or_default();
                self.push_char(*font_id, None, ch, text, def.size_dvi, advance_dvi)?;
                advance_dvi
            }
        };
        if advance {
            self.regs.h = self.regs.h.saturating_add(i64::from(advance_dvi));
        }
        Ok(())
    }

    /// Draws character `code` of a TeX font at the cursor without moving it.
    fn draw_tex_char(
        &mut self,
        font: &TexFont,
        size_dvi: i32,
        code: u32,
        resources: &mut ResourceRegistry,
        depth: usize,
    ) -> Result<(), TexBridgeError> {
        match &font.shape {
            TexFontShape::Outline { font: face, glyphs } => {
                let glyph = glyphs.get(code as usize).cloned().unwrap_or_default();
                let font_id = resources.register_font(face.descriptor.clone())?;
                let advance_dvi = font.advance(code, size_dvi);
                let gid = u32::from(glyph.glyph);
                self.push_char(font_id, Some(face), gid, glyph.text, size_dvi, advance_dvi)
            }
            TexFontShape::Virtual(shape) => {
                if depth >= MAX_VIRTUAL_DEPTH {
                    self.gfx
                        .warn("virtual fonts are nested too deeply".to_owned());
                    return Ok(());
                }
                let saved = self.regs;
                let result = self.draw_virtual_char(shape, size_dvi, code, resources, depth);
                self.regs = saved;
                result
            }
        }
    }

    fn draw_virtual_char(
        &mut self,
        shape: &VirtualShape,
        size_dvi: i32,
        code: u32,
        resources: &mut ResourceRegistry,
        depth: usize,
    ) -> Result<(), TexBridgeError> {
        let mut part = shape.default_part();
        let mut stack = Vec::new();
        for command in shape.commands(code) {
            match command {
                VfCommand::Char { code, advance } => {
                    let Some((font, scale)) = part.and_then(|number| shape.parts.get(&number))
                    else {
                        continue;
                    };
                    let size = scale_dimension(*scale, size_dvi);
                    self.draw_tex_char(font, size, code, resources, depth + 1)?;
                    if advance {
                        self.regs.h += i64::from(font.advance(code, size));
                    }
                }
                VfCommand::Rule {
                    height,
                    width,
                    advance,
                } => {
                    let width = scale_dimension(width, size_dvi);
                    self.emit_rule(scale_dimension(height, size_dvi), width)?;
                    if advance {
                        self.regs.h += i64::from(width);
                    }
                }
                VfCommand::Push => stack.push(self.regs),
                VfCommand::Pop => {
                    if let Some(saved) = stack.pop() {
                        self.regs = saved;
                    }
                }
                VfCommand::Move { right, down } => {
                    self.regs.h += i64::from(scale_dimension(right, size_dvi));
                    self.regs.v += i64::from(scale_dimension(down, size_dvi));
                }
                VfCommand::Font(number) => part = Some(number),
                VfCommand::Special(special) => {
                    self.handle_special(&special, resources, None, None)?;
                }
            }
        }
        Ok(())
    }

    /// Adds a run with a single glyph at the cursor.
    fn push_char(
        &mut self,
        font: FontId,
        face: Option<&Arc<OutlineFont>>,
        glyph_id: u32,
        unicode_cluster: String,
        size_dvi: i32,
        advance_dvi: i32,
    ) -> Result<(), TexBridgeError> {
        if self.program.is_some() {
            self.set_aside(|| Content::Char {
                font,
                face: face.cloned(),
                glyph: glyph_id,
                text: unicode_cluster,
                size: size_dvi,
                advance: advance_dvi,
            });
            return Ok(());
        }
        let size_pt = (f64::from(size_dvi) * self.dvi_to_pt).max(0.1);
        let advance_pt = f64::from(advance_dvi) * self.dvi_to_pt;
        let origin = self.scene_cursor();
        let (above, below) = glyph_extent(face.map(Arc::as_ref), glyph_id);
        let bbox = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - size_pt * above),
            canonicalize_zero(advance_pt.max(0.0)),
            canonicalize_zero(size_pt * (above + below)),
        )?;
        let run = GlyphRun {
            font,
            font_size_pt: size_pt as f32,
            color: self.active_font_color(),
            origin,
            glyphs: vec![PositionedGlyph {
                glyph_id,
                x_advance: advance_pt as f32,
                x_offset: 0.0,
                y_offset: 0.0,
                unicode_cluster,
            }],
        };
        self.gfx.push(bbox, SceneKind::GlyphRun(run));
        Ok(())
    }

    fn parse_xdv_pic_file(
        &mut self,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<StepOutcome, TexBridgeError> {
        // Format: box_type(1), matrix(6*4=24), page(2), path_len(2), path(path_len).
        if self.remaining() < 29 {
            return Ok(StepOutcome::NeedMore);
        }
        let Some(box_type) = self.take_u8() else {
            return Ok(StepOutcome::NeedMore);
        };
        let mut matrix_raw = [0i32; 6];
        for slot in &mut matrix_raw {
            let Some(v) = self.take_i32_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            *slot = v;
        }
        let Some(page) = self.take_i16_be() else {
            return Ok(StepOutcome::NeedMore);
        };
        let page_num = u32::try_from(page).unwrap_or(0);
        let Some(path_len) = self.take_u16_be() else {
            return Ok(StepOutcome::NeedMore);
        };
        let Some(path_bytes) = self.take_bytes(usize::from(path_len)) else {
            return Ok(StepOutcome::NeedMore);
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let matrix = matrix_raw.map(|v| f64::from(v) / 65536.0);
        let resolved = resolve_pic_metadata(&path, box_type, page_num, vfs, resolver);
        let size = resolved.1;
        self.place_image(resolved, page_num, size, matrix, resources)?;
        Ok(StepOutcome::Continue)
    }

    fn parse_xdv_native_font(
        &mut self,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<StepOutcome, TexBridgeError> {
        // Header: font_num(4), size(4), flags(2).
        if self.remaining() < 10 {
            return Ok(StepOutcome::NeedMore);
        }
        let (Some(font_num), Some(size_dvi), Some(flags)) =
            (self.take_u32_be(), self.take_i32_be(), self.take_u16_be())
        else {
            return Ok(StepOutcome::NeedMore);
        };

        let (font_name, face_index) = if self.xdv_version >= 6 {
            let Some(name_len) = self.take_u8() else {
                return Ok(StepOutcome::NeedMore);
            };
            let Some(name_bytes) = self.take_bytes(usize::from(name_len)) else {
                return Ok(StepOutcome::NeedMore);
            };
            let name = String::from_utf8_lossy(name_bytes).into_owned();
            let Some(idx) = self.take_u32_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            (name, idx)
        } else {
            // XDV v5 encodes 3 Pascal strings: ps_name, family_name, style_name.
            let Some(ps_len) = self.take_u8() else {
                return Ok(StepOutcome::NeedMore);
            };
            let Some(ps_bytes) = self.take_bytes(usize::from(ps_len)) else {
                return Ok(StepOutcome::NeedMore);
            };
            let ps_name = String::from_utf8_lossy(ps_bytes).into_owned();
            let Some(fam_len) = self.take_u8() else {
                return Ok(StepOutcome::NeedMore);
            };
            let Some(_fam_bytes) = self.take_bytes(usize::from(fam_len)) else {
                return Ok(StepOutcome::NeedMore);
            };
            let Some(sty_len) = self.take_u8() else {
                return Ok(StepOutcome::NeedMore);
            };
            let Some(_sty_bytes) = self.take_bytes(usize::from(sty_len)) else {
                return Ok(StepOutcome::NeedMore);
            };
            (ps_name, 0)
        };

        let color = if (flags & XDV_FLAG_COLORED) != 0 {
            let Some(rgba) = self.take_u32_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            let [r, g, b, a] = rgba.to_be_bytes();
            Some(Color::rgba8(r, g, b, a))
        } else {
            None
        };

        if (flags & XDV_FLAG_EXTEND) != 0 && self.take_i32_be().is_none() {
            return Ok(StepOutcome::NeedMore);
        }
        if (flags & XDV_FLAG_SLANT) != 0 && self.take_i32_be().is_none() {
            return Ok(StepOutcome::NeedMore);
        }
        if (flags & XDV_FLAG_EMBOLDEN) != 0 && self.take_i32_be().is_none() {
            return Ok(StepOutcome::NeedMore);
        }

        let size_pt = ((f64::from(size_dvi.unsigned_abs())) * self.dvi_to_pt).max(0.1) as f32;
        if flags & (XDV_FLAG_EXTEND | XDV_FLAG_SLANT | XDV_FLAG_EMBOLDEN) != 0 {
            self.gfx.warn(format!(
                "artificial slant, stretch or weight of font `{font_name}` is not drawn"
            ));
        }
        let face = if let Some(vfs) = vfs
            && let Some(resolver) = resolver
        {
            let loaded = resolver.load_native_font(&font_name, face_index, vfs);
            if let Some(warning) = loaded.warning {
                self.gfx.warn(warning);
            }
            let font_id = resources.register_font(loaded.font.descriptor.clone())?;
            FontFace::Native(font_id, loaded.font)
        } else {
            let desc = build_native_font_descriptor(&font_name, face_index, vfs);
            FontFace::Named(resources.register_font(desc)?)
        };
        self.fonts.insert(
            font_num,
            FontDef {
                face,
                size_dvi: size_dvi.saturating_abs(),
                size_pt,
                color,
            },
        );
        Ok(StepOutcome::Continue)
    }

    fn parse_xdv_glyph_array(
        &mut self,
        resources: &mut ResourceRegistry,
    ) -> Result<StepOutcome, TexBridgeError> {
        // Format: width(4), count(2), [(x:i32, y:i32); count], [gid:u16; count].
        if self.remaining() < 6 {
            return Ok(StepOutcome::NeedMore);
        }
        let (Some(width_dvi), Some(count)) = (self.take_i32_be(), self.take_u16_be()) else {
            return Ok(StepOutcome::NeedMore);
        };
        let n = usize::from(count);
        let needed = n.checked_mul(10).ok_or_else(|| TexBridgeError::XdvParse {
            offset: self.stream_base_offset + self.cursor,
            message: "glyph array count overflow".to_owned(),
        })?;
        if self.remaining() < needed {
            return Ok(StepOutcome::NeedMore);
        }
        let mut coords = Vec::with_capacity(n);
        for _ in 0..n {
            let (Some(x), Some(y)) = (self.take_i32_be(), self.take_i32_be()) else {
                return Ok(StepOutcome::NeedMore);
            };
            coords.push((x, y));
        }
        let mut gids = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(gid) = self.take_u16_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            gids.push(gid);
        }
        self.emit_glyph_run(width_dvi, &coords, &gids, None, resources)?;
        Ok(StepOutcome::Continue)
    }

    fn parse_xdv_glyph_string_v5(
        &mut self,
        resources: &mut ResourceRegistry,
    ) -> Result<StepOutcome, TexBridgeError> {
        // Format: width(4), count(2), [x:i32; count], [gid:u16; count].
        if self.remaining() < 6 {
            return Ok(StepOutcome::NeedMore);
        }
        let (Some(width_dvi), Some(count)) = (self.take_i32_be(), self.take_u16_be()) else {
            return Ok(StepOutcome::NeedMore);
        };
        let n = usize::from(count);
        let needed = n.checked_mul(6).ok_or_else(|| TexBridgeError::XdvParse {
            offset: self.stream_base_offset + self.cursor,
            message: "glyph string count overflow".to_owned(),
        })?;
        if self.remaining() < needed {
            return Ok(StepOutcome::NeedMore);
        }
        let mut coords = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(x) = self.take_i32_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            coords.push((x, 0));
        }
        let mut gids = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(gid) = self.take_u16_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            gids.push(gid);
        }
        self.emit_glyph_run(width_dvi, &coords, &gids, None, resources)?;
        Ok(StepOutcome::Continue)
    }

    fn parse_xdv_text_and_glyphs(
        &mut self,
        resources: &mut ResourceRegistry,
    ) -> Result<StepOutcome, TexBridgeError> {
        // Format: text_len(2), [u16; text_len], width(4), count(2), [(x:i32, y:i32); count], [gid:u16; count].
        if self.remaining() < 2 {
            return Ok(StepOutcome::NeedMore);
        }
        let Some(text_len) = self.take_u16_be() else {
            return Ok(StepOutcome::NeedMore);
        };
        let text_bytes_len = usize::from(text_len) * 2;
        if self.remaining() < text_bytes_len + 6 {
            return Ok(StepOutcome::NeedMore);
        }
        let mut utf16 = Vec::with_capacity(usize::from(text_len));
        for _ in 0..text_len {
            let Some(unit) = self.take_u16_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            utf16.push(unit);
        }
        let text = String::from_utf16_lossy(&utf16);
        let (Some(width_dvi), Some(count)) = (self.take_i32_be(), self.take_u16_be()) else {
            return Ok(StepOutcome::NeedMore);
        };
        let n = usize::from(count);
        let needed = n.checked_mul(10).ok_or_else(|| TexBridgeError::XdvParse {
            offset: self.stream_base_offset + self.cursor,
            message: "text_and_glyphs count overflow".to_owned(),
        })?;
        if self.remaining() < needed {
            return Ok(StepOutcome::NeedMore);
        }
        let mut coords = Vec::with_capacity(n);
        for _ in 0..n {
            let (Some(x), Some(y)) = (self.take_i32_be(), self.take_i32_be()) else {
                return Ok(StepOutcome::NeedMore);
            };
            coords.push((x, y));
        }
        let mut gids = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(gid) = self.take_u16_be() else {
                return Ok(StepOutcome::NeedMore);
            };
            gids.push(gid);
        }
        self.emit_glyph_run(width_dvi, &coords, &gids, Some(&text), resources)?;
        Ok(StepOutcome::Continue)
    }

    fn emit_glyph_run(
        &mut self,
        width_dvi: i32,
        coords: &[(i32, i32)],
        gids: &[u16],
        unicode_text: Option<&str>,
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        let def = self.ensure_active_font(resources)?;
        let size_pt = def.size_pt;
        let (font_id, face) = match &def.face {
            FontFace::Named(font_id) => (*font_id, None),
            FontFace::Native(font_id, face) => (*font_id, Some(face.as_ref())),
            // XeTeX addresses TeX fonts by character code, never by glyph.
            FontFace::Tex(_) => {
                self.gfx
                    .warn("ignored a glyph run in a TeX font".to_owned());
                self.regs.h = self.regs.h.saturating_add(i64::from(width_dvi));
                return Ok(());
            }
        };
        let mut origin = self.scene_cursor();
        let first_x = coords.first().map_or(0, |(x, _)| *x);
        let run_end = origin.x + f64::from(width_dvi) * self.dvi_to_pt;
        origin.x = canonicalize_zero(origin.x + f64::from(first_x) * self.dvi_to_pt);
        let color = self.active_font_color();
        let chars: Vec<char> = unicode_text
            .map(|t| t.chars().collect())
            .unwrap_or_default();

        let count = coords.len().min(gids.len());
        let mut glyphs = Vec::with_capacity(count);
        let mut min_x = origin.x;
        let mut max_x = origin.x;
        let mut min_y = origin.y - f64::from(size_pt) * TEXT_EXTENT.0;
        let mut max_y = origin.y + f64::from(size_pt) * TEXT_EXTENT.1;

        for i in 0..count {
            let (xi, yi) = coords[i];
            let next_xi = if i + 1 < count {
                coords[i + 1].0
            } else {
                width_dvi
            };
            let x_adv_pt = (f64::from(next_xi - xi)) * self.dvi_to_pt;
            let x_pos_pt = origin.x + f64::from(xi - first_x) * self.dvi_to_pt;
            let y_off_pt = (f64::from(yi)) * self.dvi_to_pt;
            min_x = min_x.min(x_pos_pt);
            max_x = max_x.max(x_pos_pt + x_adv_pt.max(0.0));
            let (above, below) = glyph_extent(face, u32::from(gids[i]));
            min_y = min_y.min(origin.y + y_off_pt - f64::from(size_pt) * above);
            max_y = max_y.max(origin.y + y_off_pt + f64::from(size_pt) * below);

            let unicode_cluster = if let Some(text) = unicode_text {
                if i + 1 == count && chars.len() > count {
                    chars[i..].iter().collect()
                } else if let Some(&ch) = chars.get(i) {
                    ch.to_string()
                } else if count == 1 {
                    text.to_owned()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            glyphs.push(PositionedGlyph {
                glyph_id: u32::from(gids[i]),
                x_advance: x_adv_pt as f32,
                x_offset: 0.0,
                y_offset: y_off_pt as f32,
                unicode_cluster,
            });
        }

        max_x = max_x.max(run_end);

        let bbox = Rect::from_min_max(
            canonicalize_zero(min_x),
            canonicalize_zero(min_y),
            canonicalize_zero(max_x.max(min_x)),
            canonicalize_zero(max_y.max(min_y)),
        )?;
        let run = GlyphRun {
            font: font_id,
            font_size_pt: size_pt,
            color,
            origin,
            glyphs,
        };
        self.gfx.push(bbox, SceneKind::GlyphRun(run));
        self.regs.h = self.regs.h.saturating_add(i64::from(width_dvi));
        Ok(())
    }

    fn handle_special(
        &mut self,
        special: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        mut resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let trimmed = special.trim();
        let at = (self.regs.h, self.regs.v);
        if self.program.is_some()
            && self.add_to_program(trimmed, at, vfs.zip(resolver.as_deref_mut()))
        {
            return Ok(());
        }
        if self.xdv_version == DVI_VERSION
            && (trimmed.starts_with('!') || trimmed.starts_with("header"))
        {
            // Read when the page began.
            return Ok(());
        }
        if let Some(body) = trimmed.strip_prefix("pdf:") {
            return self.handle_pdf_special(body, resources, vfs, resolver);
        }
        if let Some(body) = trimmed.strip_prefix("x:") {
            self.handle_xetex_special(body);
            return Ok(());
        }
        if let Some(rest) = trimmed.strip_prefix("papersize=") {
            if let Some((width, height)) = rest.split_once(',') {
                let size = parse_tex_dim_pt(width).zip(parse_tex_dim_pt(height));
                self.set_page_size(size, true);
            }
            return Ok(());
        }
        if let Some(figure) = FigureSpecial::parse(trimmed) {
            let for_xetex = self.xdv_version != DVI_VERSION;
            let place = |area| figure.place(area, for_xetex);
            let files = vfs.zip(resolver);
            return self.place_postscript(&figure.path, &place, resources, files);
        }
        if let Some(commands) = parse_command(trimmed) {
            return self.run_postscript(commands, resources, vfs, resolver);
        }
        if let ("color", args) = split_command(trimmed) {
            match split_command(args) {
                ("push", spec) => self.push_color(parse_color_spec(spec), spec),
                ("pop", _) => self.gfx.pop_color(),
                ("", _) => {}
                _ => match parse_color_spec(args) {
                    Some(color) => self.gfx.set_color(color),
                    None => self.gfx.warn(format!("unsupported color `{args}`")),
                },
            }
            if let Some(program) = &mut self.program {
                program.set_color(self.gfx.fill_color(), at);
            }
        } else if let ("background", args) = split_command(trimmed) {
            self.set_background(args);
        } else if let Some(message) = unsupported::plain_special(trimmed) {
            self.gfx.warn_once(message);
        }
        Ok(())
    }

    fn set_background(&mut self, color: &str) {
        // `\nopagecolor` writes a program that paints nothing.
        if color.trim_start().starts_with('"') {
            self.gfx.set_background(Color::WHITE);
            return;
        }
        match parse_pdf_color(color) {
            Some(color) => self.gfx.set_background(color),
            None => self.gfx.warn(format!("unsupported color `{color}`")),
        }
    }

    /// Keeps something for the program of the page, if it has one.
    fn set_aside(&mut self, what: impl FnOnce() -> Content) -> bool {
        let at = (self.regs.h, self.regs.v);
        let Some(program) = &mut self.program else {
            return false;
        };
        program.draw(Draw { at, what: what() });
        true
    }

    /// Prepares for a page with these specials.
    fn begin_program(
        &mut self,
        specials: &[Vec<u8>],
        files: Option<(&Vfs, &mut TexAssetResolver)>,
    ) {
        let Some((vfs, resolver)) = files else {
            return;
        };
        let mut load = |name: &str| {
            let file = resolver.resolve_read(name, None, vfs)?;
            Some(file.bytes)
        };
        for problem in self.prologue.read(specials, &mut load) {
            self.gfx.warn_once(problem);
        }
        self.program = self.prologue.needs_program(specials).then(|| {
            let captures_text = self.prologue.captures_text;
            PageProgram::new(self.dvi_to_pt, self.magnification, captures_text)
        });
    }

    /// Adds a special to the program of the page, and returns whether that is all to do.
    fn add_to_program(
        &mut self,
        special: &str,
        at: (i64, i64),
        files: Option<(&Vfs, &mut TexAssetResolver)>,
    ) -> bool {
        let Some(program) = &mut self.program else {
            return false;
        };
        let load = |path: &str| {
            let (vfs, resolver) = files?;
            Some(resolver.resolve_read(path, None, vfs)?.bytes)
        };
        if let Some(figure) =
            FigureSpecial::parse(special).filter(|_| self.prologue.changes_figures)
        {
            let Some(file) = load(&figure.path) else {
                return false;
            };
            program.figure(&figure.options, &file, at);
            return true;
        }
        if let Some([PsCommand::PlotFile(path)]) = parse_command(special).as_deref() {
            match load(path) {
                Some(file) => program.file(&file, at),
                None => self
                    .gfx
                    .warn_once(format!("the PostScript figure `{path}` cannot be read")),
            }
            return true;
        }
        program.special(special, at)
    }

    /// Runs the PostScript of a page, and draws what was set aside where it says.
    fn run_program(
        &mut self,
        mut program: PageProgram,
        resources: &mut ResourceRegistry,
        files: Option<(&Vfs, &mut TexAssetResolver)>,
    ) -> Result<(), TexBridgeError> {
        let Some((vfs, resolver)) = files else {
            return Ok(());
        };
        let size = self.current_page_size;
        let mut load = |name: &str| {
            let file = resolver.resolve_read(name, None, vfs)?;
            Some(file.bytes)
        };
        let code = program.finish(
            &self.prologue,
            size,
            (self.regs.h, self.regs.v),
            self.page_color,
            &mut load,
        );
        let in_place = |number| Layer::Content {
            number,
            matrix: unchanged(size.height),
            paint: String::new(),
            clips: String::new(),
        };
        let mut page = match code {
            Some(code) => resolver.run_page(&code, &program, size, vfs),
            None => {
                self.gfx
                    .warn_once("the PostScript files of dvips are missing".to_owned());
                hlx_ps::Page {
                    layers: (0..program.runs.len()).map(in_place).collect(),
                    ..hlx_ps::Page::default()
                }
            }
        };
        for warning in page.warnings {
            self.gfx.warn_once(warning);
        }
        if page.is_cut {
            // The text behind the place is still worth reading.
            let numbers = page.layers.iter().filter_map(|layer| match layer {
                Layer::Content { number, .. } => Some(*number),
                Layer::Operators(_) | Layer::Picture(_) => None,
            });
            let next = numbers.max().map_or(0, |last| last + 1);
            page.layers.extend((next..program.runs.len()).map(in_place));
        }
        for layer in page.layers {
            match layer {
                Layer::Operators(operators) => {
                    let mut pictures = Pictures {
                        resources,
                        resolver: None,
                    };
                    self.gfx.begin_transform();
                    let operators = format!("0 g 0 G {operators}");
                    self.gfx.run_literal(&operators, None, &mut pictures)?;
                    self.gfx.end_transform();
                }
                Layer::Picture(pdf) => {
                    let hash = resolver.add_picture(pdf);
                    let image = (ImageFormat::PdfXObject, size, hash);
                    let corner = Point {
                        x: 0.0,
                        y: size.height,
                    };
                    let corner = self.gfx.place(corner);
                    self.place_image_at(corner, image, 1, size, IDENTITY_MATRIX, resources)?;
                }
                Layer::Content {
                    number,
                    matrix,
                    paint,
                    clips,
                } => {
                    let run = program.runs.get(number).map_or(&[][..], Vec::as_slice);
                    let mut operators = format!("{clips}{paint}");
                    if let Some(change) = change_of(matrix, size.height) {
                        for value in change {
                            operators.push_str(&format!("{value} "));
                        }
                        operators.push_str("cm");
                    }
                    let mut pictures = Pictures {
                        resources: &mut *resources,
                        resolver: None,
                    };
                    self.gfx.begin_transform();
                    self.gfx.run_literal(&operators, None, &mut pictures)?;
                    for draw in run {
                        self.draw(draw, resources)?;
                    }
                    self.gfx.end_transform();
                }
            }
        }
        for note in &page.notes {
            if let Some(mark) = read_note(note, size.height, &mut self.open_bookmarks) {
                self.apply_mark(mark)?;
            }
        }
        Ok(())
    }

    fn draw(
        &mut self,
        draw: &Draw,
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        (self.regs.h, self.regs.v) = draw.at;
        match &draw.what {
            Content::Char {
                font,
                face,
                glyph,
                text,
                size,
                advance,
            } => self.push_char(*font, face.as_ref(), *glyph, text.clone(), *size, *advance),
            Content::Rule { height, width } => self.emit_rule(*height, *width),
            Content::Image {
                image,
                page,
                size,
                matrix,
            } => self.place_image(*image, *page, *size, *matrix, resources),
            Content::Figure { image, placement } => {
                self.place_figure(*image, *placement, resources)
            }
        }
    }

    fn apply_mark(&mut self, mark: Mark) -> Result<(), TexBridgeError> {
        let height = self.current_page_size.height;
        match mark {
            Mark::Annotation([left, bottom, right, top], dictionary) => {
                if let Some(message) = unsupported::annotation(&dictionary) {
                    self.gfx.warn_once(message);
                }
                if let Some(target) = parse_link_target(&dictionary) {
                    let rect = Rect::new(
                        canonicalize_zero(left),
                        canonicalize_zero(height - top),
                        canonicalize_zero(right - left),
                        canonicalize_zero(top - bottom),
                    )?;
                    let border = parse_link_border(&dictionary);
                    self.gfx.push_link(rect, target, border);
                }
            }
            Mark::Destination(name, top) => {
                let y = canonicalize_zero((height - top).max(0.0));
                self.destinations.insert(name, (self.page_counter, y));
            }
            Mark::Bookmark(arguments) => self.handle_pdf_outline(&arguments),
            Mark::Entries(object, entries) => self.put_into(object, &entries),
        }
        Ok(())
    }

    fn run_postscript(
        &mut self,
        commands: Vec<PsCommand>,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        mut resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let cursor = self.cursor_point();
        for command in commands {
            match command {
                PsCommand::Save => self.gfx.begin_transform(),
                PsCommand::Restore => self.gfx.end_transform(),
                PsCommand::Rotate(degrees) => self.gfx.concat_at(rotation(degrees), cursor),
                PsCommand::Scale(x, y) => {
                    self.gfx.concat_at([x, 0.0, 0.0, y, 0.0, 0.0], cursor);
                }
                PsCommand::StartFigure(numbers) => self.tex_figure = Some(numbers),
                PsCommand::EndFigure => self.tex_figure = None,
                PsCommand::Nothing => {}
                PsCommand::PlotFile(path) => {
                    let numbers = self.tex_figure;
                    let place = |[left, bottom, ..]: [f64; 4]| {
                        let Some([width, height, llx, lly, urx, ury]) = numbers else {
                            let matrix = [1.0, 0.0, 0.0, 1.0, left, bottom];
                            return Placement { matrix, clip: None };
                        };
                        let ratio =
                            |size: f64, side: f64| if side > 0.0 { size / side } else { 1.0 };
                        let (x, y) = (ratio(width, urx - llx), ratio(height, ury - lly));
                        // The top of the figure is at the current point.
                        let matrix = [x, 0.0, 0.0, y, x * (left - llx), y * (bottom - ury)];
                        Placement { matrix, clip: None }
                    };
                    let files = vfs.zip(resolver.as_deref_mut());
                    self.place_postscript(&path, &place, resources, files)?;
                }
            }
        }
        Ok(())
    }

    /// Draws a PostScript figure where `place` puts it, given its bounding box.
    fn place_postscript(
        &mut self,
        path: &str,
        place: &dyn Fn([f64; 4]) -> Placement,
        resources: &mut ResourceRegistry,
        files: Option<(&Vfs, &mut TexAssetResolver)>,
    ) -> Result<(), TexBridgeError> {
        let figure = files.and_then(|(vfs, resolver)| resolver.load_postscript(path, vfs));
        let Some(figure) = figure else {
            self.gfx
                .warn_once(format!("the PostScript figure `{path}` cannot be read"));
            return Ok(());
        };
        for warning in figure.warnings {
            self.gfx.warn_once(format!("figure `{path}`: {warning}"));
        }
        let [left, bottom, right, top] = figure.bounding_box;
        let size = Size {
            width: right - left,
            height: top - bottom,
        };
        let placement = place(figure.bounding_box);
        let image = (ImageFormat::PdfXObject, size, figure.hash);
        self.place_figure(image, placement, resources)
    }

    fn place_figure(
        &mut self,
        image: (ImageFormat, Size, ContentHash),
        placement: Placement,
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        if self.set_aside(|| Content::Figure { image, placement }) {
            return Ok(());
        }
        let Placement { matrix, clip } = placement;
        let size = image.1;
        let Some([x0, y0, x1, y1]) = clip else {
            return self.place_image(image, 1, size, matrix, resources);
        };
        let cursor = self.cursor_point();
        self.gfx.begin_transform();
        self.gfx.concat_at(matrix, cursor);
        let area = format!("{x0} {y0} {} {} re W n", x1 - x0, y1 - y0);
        let mut pictures = Pictures {
            resources,
            resolver: None,
        };
        self.gfx.run_literal(&area, Some(cursor), &mut pictures)?;
        self.place_image(image, 1, size, IDENTITY_MATRIX, resources)?;
        self.gfx.end_transform();
        Ok(())
    }

    /// Handles `x:` specials, which `graphicx` uses for `\scalebox` and `\rotatebox`.
    fn handle_xetex_special(&mut self, body: &str) {
        let cursor = self.cursor_point();
        let (command, args) = split_command(body);
        match (command, parse_numbers(args).as_slice()) {
            ("gsave", _) => self.gfx.begin_transform(),
            ("grestore", _) => self.gfx.end_transform(),
            ("scale", &[sx, sy, ..]) => {
                self.gfx.concat_at([sx, 0.0, 0.0, sy, 0.0, 0.0], cursor);
            }
            ("rotate", &[degrees, ..]) => self.gfx.concat_at(rotation(degrees), cursor),
            _ => {
                if let Some(message) = unsupported::xetex_special(command, args) {
                    self.gfx.warn_once(message);
                }
            }
        }
    }

    fn handle_pdf_special(
        &mut self,
        body: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let cursor = self.cursor_point();
        let (command, args) = split_command(body);
        if matches!(command, "image" | "epdf" | "box") {
            return self.handle_pdf_image(args, resources, vfs, resolver);
        }
        let mut pictures = Pictures {
            resources,
            resolver,
        };
        match command {
            "code" => self.gfx.run_literal(args, None, &mut pictures)?,
            "literal" => match split_command(args) {
                ("direct" | "page", literal) => {
                    self.gfx.run_literal(literal, None, &mut pictures)?;
                }
                _ => self.gfx.run_literal(args, Some(cursor), &mut pictures)?,
            },
            "content" => {
                self.gfx.begin_transform();
                self.gfx.run_literal(args, Some(cursor), &mut pictures)?;
                self.gfx.end_transform();
            }
            "bcontent" => self.gfx.begin_content(cursor),
            "econtent" => self.gfx.end_content(),
            "btrans" | "bt" | "begintransform" | "begintrans" => {
                self.gfx.begin_transform();
                if let Some(matrix) = parse_transform_options(args) {
                    self.gfx.concat_at(matrix, cursor);
                }
            }
            "etrans" | "et" | "endtransform" | "endtrans" => self.gfx.end_transform(),
            "bcolor" | "bc" | "begincolor" => self.push_color(parse_pdf_color(args), args),
            "ecolor" | "ec" | "endcolor" => self.gfx.pop_color(),
            "setcolor" | "sc" | "scolor" => {
                if let Some(color) = parse_pdf_color(args) {
                    self.gfx.set_color(color);
                }
            }
            "pagesize" => {
                let size = dim_option(args, "width").zip(dim_option(args, "height"));
                self.set_page_size(size, false);
            }
            "dest" => self.handle_pdf_dest(args),
            "outline" | "out" => self.handle_pdf_outline(args),
            "bgcolor" | "bgc" | "bg" => self.set_background(args),
            "docinfo" => self.put_into("docinfo", &parse_entries(args).unwrap_or_default()),
            // Another way to add to the catalog.
            "docview" => self.put_into("catalog", &parse_entries(args).unwrap_or_default()),
            "put" => {
                if let Some((name, entries)) = self.gfx.put_object(args) {
                    self.put_into(&name, &entries);
                }
            }
            "ann" | "annot" | "annotate" | "annotation" => self.handle_pdf_ann(args)?,
            "bann" | "bannot" | "beginann" => {
                self.gfx.end_link();
                if let Some(message) = unsupported::annotation(args) {
                    self.gfx.warn_once(message);
                }
                if let Some(target) = parse_link_target(args) {
                    self.gfx.begin_link(target, parse_link_border(args));
                }
            }
            "eann" | "eannot" | "endann" => self.gfx.end_link(),
            _ => {
                if !self
                    .gfx
                    .run_object_special(command, args, cursor, &mut pictures)?
                    && let Some(message) = unsupported::pdf_special(command, args)
                {
                    self.gfx.warn_once(message);
                }
            }
        }
        Ok(())
    }

    /// Pushes `color`; an unrecognized one re-pushes the current colour so pops stay balanced.
    fn push_color(&mut self, color: Option<Color>, spec: &str) {
        let color = color.unwrap_or_else(|| {
            self.gfx.warn(format!("unsupported color `{spec}`"));
            self.gfx.fill_color()
        });
        self.gfx.push_color(color);
    }

    fn set_page_size(&mut self, size: Option<(f64, f64)>, is_default: bool) {
        let Some((width, height)) = size.filter(|&(w, h)| w > 0.0 && h > 0.0) else {
            return;
        };
        let size = Size { width, height };
        self.current_page_size = size;
        if is_default {
            self.default_page_size = size;
        }
        self.gfx.set_page_size(size);
    }

    fn handle_pdf_outline(&mut self, args: &str) {
        let height = self.current_page_size.height;
        if !self.document.add_bookmark(args, self.page_counter, height) {
            self.gfx
                .warn_once("ignored a malformed PDF bookmark".to_owned());
        } else if has_unknown_action(args) {
            self.gfx.warn_once(unsupported::LINK_ACTIONS.to_owned());
        }
    }

    /// Adds `entries` to an object that the file has by itself, such as `@catalog`.
    fn put_into(&mut self, name: &str, entries: &Entries) {
        match name {
            "docinfo" => self.document.add_info(entries),
            "catalog" => {
                if let Some(mode) = find_entry(entries, "PageMode") {
                    self.document.set_page_mode(mode);
                }
                let gfx = &self.gfx;
                if let Some(labels) = find_entry(entries, "PageLabels")
                    && !(self.document).set_page_labels(labels, |value| gfx.dictionary(value))
                {
                    self.gfx.warn_once(unsupported::PAGE_LABELS.to_owned());
                }
            }
            "thispage" => {
                if let Some(angle) = find_entry(entries, "Rotate") {
                    self.gfx.set_page_turn(angle);
                }
            }
            _ => {}
        }
        for message in unsupported::put_into(name, entries) {
            self.gfx.warn_once(message);
        }
    }

    fn handle_pdf_dest(&mut self, args: &str) {
        let Some((name, page, y)) = parse_dest(args) else {
            self.gfx.warn("ignored a malformed pdf:dest".to_owned());
            return;
        };
        let y_pt = match y {
            DestY::Cursor => {
                let at = self.scene_cursor();
                let point = Rect {
                    x: at.x,
                    y: at.y,
                    width: 0.0,
                    height: 0.0,
                };
                self.gfx.to_page_space(point).y
            }
            DestY::Top => 0.0,
            DestY::FromBottom(y) => self.current_page_size.height - y,
        };
        let y_pt = canonicalize_zero(y_pt.max(0.0));
        self.destinations
            .insert(name, (page.unwrap_or(self.page_counter), y_pt));
    }

    fn handle_pdf_ann(&mut self, args: &str) -> Result<(), TexBridgeError> {
        let (options, dict) = args.split_at(args.find("<<").unwrap_or(args.len()));
        if let Some(message) = unsupported::annotation(dict) {
            self.gfx.warn_once(message);
        }
        let Some(target) = parse_link_target(dict) else {
            return Ok(());
        };
        let width = dim_option(options, "width").unwrap_or(72.0).max(0.0);
        let height = dim_option(options, "height").unwrap_or(12.0).max(0.0);
        let depth = dim_option(options, "depth").unwrap_or(0.0).max(0.0);
        let origin = self.scene_cursor();
        let rect = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - height),
            canonicalize_zero(width),
            canonicalize_zero(height + depth),
        )?;
        let border = parse_link_border(dict);
        self.gfx
            .push_link(self.gfx.to_page_space(rect), target, border);
        Ok(())
    }

    fn handle_pdf_image(
        &mut self,
        args: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let Some((options, path)) = parse_image_args(args) else {
            self.gfx
                .warn("ignored a pdf:image without a file name".to_owned());
            return Ok(());
        };
        let page = number_option(options, "page").map_or(1, |p| p.max(1.0) as u32);
        let resolved = resolve_pic_metadata(&path, 0, page, vfs, resolver);
        let natural = resolved.1;
        let ratio = |a: f64, b: f64| if b > 0.0 { a / b } else { 1.0 };
        let size = match (dim_option(options, "width"), dim_option(options, "height")) {
            (Some(w), Some(h)) => Size {
                width: w.max(0.0),
                height: h.max(0.0),
            },
            (Some(w), None) => Size {
                width: w.max(0.0),
                height: natural.height * ratio(w.max(0.0), natural.width),
            },
            (None, Some(h)) => Size {
                width: natural.width * ratio(h.max(0.0), natural.height),
                height: h.max(0.0),
            },
            (None, None) => natural,
        };
        let matrix = parse_transform_options(options).unwrap_or(IDENTITY_MATRIX);
        self.place_image(resolved, page, size, matrix, resources)
    }

    /// Registers an image and places it with its lower-left corner at the cursor, transformed by
    /// the Y-up PDF `matrix` about that corner.
    fn place_image(
        &mut self,
        image: (ImageFormat, Size, ContentHash),
        page: u32,
        size: Size,
        matrix: [f64; 6],
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        if self.set_aside(|| Content::Image {
            image,
            page,
            size,
            matrix,
        }) {
            return Ok(());
        }
        self.place_image_at(self.scene_cursor(), image, page, size, matrix, resources)
    }

    fn place_image_at(
        &mut self,
        origin: Point,
        (format, intrinsic_size, content_hash): (ImageFormat, Size, ContentHash),
        page: u32,
        size: Size,
        matrix: [f64; 6],
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        if format == ImageFormat::PdfXObject && page > 1 {
            self.gfx.warn(format!(
                "page {page} of a multi-page PDF figure was requested; page 1 is embedded instead"
            ));
        }
        let image_id = resources.register_image(ImageDescriptor {
            format,
            intrinsic_size,
            content_hash,
        })?;
        let dest_rect = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - size.height),
            canonicalize_zero(size.width),
            canonicalize_zero(size.height),
        )?;
        let transform = if matrix == IDENTITY_MATRIX {
            Transform2D::IDENTITY
        } else {
            scene_matrix(matrix, origin)
        };
        self.gfx.push(
            transform.transform_rect(dest_rect),
            SceneKind::Image(ImageItem {
                image_id,
                dest_rect,
                transform,
            }),
        );
        Ok(())
    }
}

enum StepOutcome {
    Continue,
    NeedMore,
    EmittedPage(PageScene),
    Post,
}

fn canonicalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Height above and depth below the baseline that a glyph may cover, in em. At least the height of
/// ordinary text, so that every glyph on a line covers the same band.
pub(crate) fn glyph_extent(face: Option<&OutlineFont>, glyph: u32) -> (f64, f64) {
    let (above, below) = TEXT_EXTENT;
    match face.and_then(|face| face.extent(glyph)) {
        Some((low, high)) => (above.max(f64::from(high)), below.max(-f64::from(low))),
        None => TEXT_EXTENT,
    }
}

fn infer_font_style(name: &str) -> FontStyle {
    let lower = name.to_ascii_lowercase();
    if lower.contains("italic") || lower.contains("it") && lower.contains("lmroman") {
        FontStyle::Italic
    } else if lower.contains("oblique") || lower.contains("slant") {
        FontStyle::Oblique
    } else {
        FontStyle::Normal
    }
}

fn infer_font_weight(name: &str) -> u16 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bold") || lower.contains("bx") {
        700
    } else {
        400
    }
}

fn build_native_font_descriptor(
    font_name: &str,
    face_index: u32,
    vfs: Option<&Vfs>,
) -> FontDescriptor {
    if let Some(vfs) = vfs
        && let Ok(Some(fid)) = vfs.file_id(font_name)
        && let Ok(resolved) = vfs.read(fid)
        && let Ok(face) = ttf_parser::Face::parse(&resolved.bytes, face_index)
    {
        let units_per_em = face.units_per_em().max(1);
        let style = if face.is_italic() {
            FontStyle::Italic
        } else if face.is_oblique() {
            FontStyle::Oblique
        } else {
            FontStyle::Normal
        };
        let weight = face.weight().to_number().clamp(1, 1000);
        return FontDescriptor {
            family_name: font_name.to_owned(),
            postscript_name: font_name.to_owned(),
            style,
            weight,
            content_hash: resolved.hash,
            units_per_em,
        };
    }

    let hash_input = format!("xdv-native-font:{font_name}:{face_index}");
    FontDescriptor {
        family_name: font_name.to_owned(),
        postscript_name: font_name.to_owned(),
        style: infer_font_style(font_name),
        weight: infer_font_weight(font_name),
        content_hash: ContentHash::hash_bytes(hash_input.as_bytes()),
        units_per_em: 1000,
    }
}

fn resolve_pic_metadata(
    path: &str,
    box_type: u8,
    page: u32,
    vfs: Option<&Vfs>,
    resolver: Option<&mut TexAssetResolver>,
) -> (ImageFormat, Size, ContentHash) {
    if let Some(vfs) = vfs {
        if let Some(res) = resolver
            && let Some(asset) = res.load_picture(path, vfs)
        {
            if let Some(media) = probe_media(&asset.bytes, path, box_type, page) {
                return (media.format, media.size_pt(), asset.hash);
            }
            let fmt = format_from_path_or_box(path, box_type);
            return (
                fmt,
                Size {
                    width: 100.0,
                    height: 100.0,
                },
                asset.hash,
            );
        }

        let trimmed = path.strip_prefix("./").unwrap_or(path);
        let resolved = vfs
            .resolve_path(path)
            .ok()
            .flatten()
            .or_else(|| vfs.resolve_path(trimmed).ok().flatten());
        if let Some(found) = resolved {
            if let Some(media) = probe_media(&found.bytes, path, box_type, page) {
                return (media.format, media.size_pt(), found.hash);
            }
            let fmt = format_from_path_or_box(path, box_type);
            return (
                fmt,
                Size {
                    width: 100.0,
                    height: 100.0,
                },
                found.hash,
            );
        }
    }

    let fmt = format_from_path_or_box(path, box_type);
    (
        fmt,
        Size {
            width: 100.0,
            height: 100.0,
        },
        ContentHash::hash_bytes(path.as_bytes()),
    )
}

fn format_from_path_or_box(path: &str, box_type: u8) -> ImageFormat {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        ImageFormat::Png
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        ImageFormat::Jpeg
    } else if lower.ends_with(".svg") {
        ImageFormat::Svg
    } else if box_type != 0 || lower.ends_with(".pdf") {
        ImageFormat::PdfXObject
    } else {
        ImageFormat::Png
    }
}

/// Deterministic encoder for spec-compliant DVI/XDV v5 and v7 byte streams.
///
/// Used by unit tests and the in-repo mock snapshot worker to emit genuine XDV streams.
#[derive(Debug, Clone, Default)]
pub struct XdvBuilder {
    bytes: Vec<u8>,
}

impl XdvBuilder {
    /// Creates an empty [`XdvBuilder`].
    #[must_use]
    pub fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    /// Consumes the builder and returns the encoded XDV bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Appends a DVI/XDV preamble (`247`) using standard TeX scaled-point units
    /// (`num=25400000, den=473628672, mag=1000`).
    pub fn preamble(&mut self, version: u8, comment: &str) -> &mut Self {
        self.bytes.push(247);
        self.bytes.push(version);
        self.bytes.extend_from_slice(&25_400_000u32.to_be_bytes());
        self.bytes.extend_from_slice(&473_628_672u32.to_be_bytes());
        self.bytes.extend_from_slice(&1_000u32.to_be_bytes());
        let c = comment.as_bytes();
        let len = c.len().min(255) as u8;
        self.bytes.push(len);
        self.bytes.extend_from_slice(&c[..usize::from(len)]);
        self
    }

    /// Appends a `BOP` (`139`) opcode for 1-based `page_number`.
    pub fn bop(&mut self, page_number: i32) -> &mut Self {
        self.bytes.push(139);
        self.bytes.extend_from_slice(&page_number.to_be_bytes());
        for _ in 0..9 {
            self.bytes.extend_from_slice(&0i32.to_be_bytes());
        }
        self.bytes.extend_from_slice(&(-1i32).to_be_bytes());
        self
    }

    /// Appends an `EOP` (`140`) opcode.
    pub fn eop(&mut self) -> &mut Self {
        self.bytes.push(140);
        self
    }

    /// Appends `PUSH` (`141`).
    pub fn push(&mut self) -> &mut Self {
        self.bytes.push(141);
        self
    }

    /// Appends `POP` (`142`).
    pub fn pop(&mut self) -> &mut Self {
        self.bytes.push(142);
        self
    }

    /// Appends `right4` (`146`).
    pub fn right4(&mut self, dx_dvi: i32) -> &mut Self {
        self.bytes.push(146);
        self.bytes.extend_from_slice(&dx_dvi.to_be_bytes());
        self
    }

    /// Appends `down4` (`160`).
    pub fn down4(&mut self, dy_dvi: i32) -> &mut Self {
        self.bytes.push(160);
        self.bytes.extend_from_slice(&dy_dvi.to_be_bytes());
        self
    }

    /// Appends `set_rule` (`132`).
    pub fn set_rule(&mut self, height_dvi: i32, width_dvi: i32) -> &mut Self {
        self.bytes.push(132);
        self.bytes.extend_from_slice(&height_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&width_dvi.to_be_bytes());
        self
    }

    /// Appends `set_char` (`0..=127`) or `set4` (`131`).
    pub fn set_char(&mut self, ch: u32) -> &mut Self {
        if ch <= 127 {
            self.bytes.push(ch as u8);
        } else {
            self.bytes.push(131);
            self.bytes.extend_from_slice(&ch.to_be_bytes());
        }
        self
    }

    /// Appends `fnt_def1` (`243`).
    pub fn fnt_def1(&mut self, font_num: u8, scale_dvi: u32, name: &str) -> &mut Self {
        self.bytes.push(243);
        self.bytes.push(font_num);
        self.bytes.extend_from_slice(&0u32.to_be_bytes());
        self.bytes.extend_from_slice(&scale_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&scale_dvi.to_be_bytes());
        self.bytes.push(0); // area_len
        let n = name.as_bytes();
        let len = n.len().min(255) as u8;
        self.bytes.push(len);
        self.bytes.extend_from_slice(&n[..usize::from(len)]);
        self
    }

    /// Appends `fnt_num_0..=63` (`171..=234`) or `fnt4` (`238`).
    pub fn select_font(&mut self, font_num: u32) -> &mut Self {
        if font_num <= 63 {
            self.bytes.push(171 + font_num as u8);
        } else {
            self.bytes.push(238);
            self.bytes.extend_from_slice(&font_num.to_be_bytes());
        }
        self
    }

    /// Appends an `xxx1` (`239`) or `xxx4` (`242`) special opcode.
    pub fn special(&mut self, content: &str) -> &mut Self {
        let b = content.as_bytes();
        if let Ok(len) = u8::try_from(b.len()) {
            self.bytes.push(239);
            self.bytes.push(len);
        } else {
            self.bytes.push(242);
            self.bytes
                .extend_from_slice(&(b.len() as u32).to_be_bytes());
        }
        self.bytes.extend_from_slice(b);
        self
    }

    /// Appends an XDV v6/v7 `define_native_font` (`252`) opcode.
    pub fn define_native_font_v7(
        &mut self,
        font_num: u32,
        size_dvi: i32,
        name: &str,
        face_index: u32,
        rgba: Option<[u8; 4]>,
    ) -> &mut Self {
        let flags = if rgba.is_some() { XDV_FLAG_COLORED } else { 0 };
        self.bytes.push(252);
        self.bytes.extend_from_slice(&font_num.to_be_bytes());
        self.bytes.extend_from_slice(&size_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&flags.to_be_bytes());
        let n = name.as_bytes();
        let len = n.len().min(255) as u8;
        self.bytes.push(len);
        self.bytes.extend_from_slice(&n[..usize::from(len)]);
        self.bytes.extend_from_slice(&face_index.to_be_bytes());
        if let Some(c) = rgba {
            self.bytes.extend_from_slice(&c);
        }
        self
    }

    /// Appends an XDV v5 `define_native_font` (`252`) opcode.
    pub fn define_native_font_v5(
        &mut self,
        font_num: u32,
        size_dvi: i32,
        ps_name: &str,
        family: &str,
        style: &str,
    ) -> &mut Self {
        self.bytes.push(252);
        self.bytes.extend_from_slice(&font_num.to_be_bytes());
        self.bytes.extend_from_slice(&size_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&0u16.to_be_bytes());
        for part in [ps_name, family, style] {
            let b = part.as_bytes();
            let len = b.len().min(255) as u8;
            self.bytes.push(len);
            self.bytes.extend_from_slice(&b[..usize::from(len)]);
        }
        self
    }

    /// Appends an XDV `set_glyph_array` (`253`) opcode.
    pub fn glyph_array(
        &mut self,
        width_dvi: i32,
        coords: &[(i32, i32)],
        gids: &[u16],
    ) -> &mut Self {
        let count = coords.len().min(gids.len()).min(u16::MAX as usize);
        self.bytes.push(253);
        self.bytes.extend_from_slice(&width_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&(count as u16).to_be_bytes());
        for &(x, y) in &coords[..count] {
            self.bytes.extend_from_slice(&x.to_be_bytes());
            self.bytes.extend_from_slice(&y.to_be_bytes());
        }
        for &gid in &gids[..count] {
            self.bytes.extend_from_slice(&gid.to_be_bytes());
        }
        self
    }

    /// Appends an XDV v5 `set_glyph_string` (`254`) opcode.
    pub fn glyph_string_v5(&mut self, width_dvi: i32, xs: &[i32], gids: &[u16]) -> &mut Self {
        let count = xs.len().min(gids.len()).min(u16::MAX as usize);
        self.bytes.push(254);
        self.bytes.extend_from_slice(&width_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&(count as u16).to_be_bytes());
        for &x in &xs[..count] {
            self.bytes.extend_from_slice(&x.to_be_bytes());
        }
        for &gid in &gids[..count] {
            self.bytes.extend_from_slice(&gid.to_be_bytes());
        }
        self
    }

    /// Appends an XDV v6/v7 `set_text_and_glyphs` (`254`) opcode.
    pub fn text_and_glyphs(
        &mut self,
        text: &str,
        width_dvi: i32,
        coords: &[(i32, i32)],
        gids: &[u16],
    ) -> &mut Self {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let count = coords.len().min(gids.len()).min(u16::MAX as usize);
        self.bytes.push(254);
        self.bytes
            .extend_from_slice(&(utf16.len().min(u16::MAX as usize) as u16).to_be_bytes());
        for &unit in utf16.iter().take(u16::MAX as usize) {
            self.bytes.extend_from_slice(&unit.to_be_bytes());
        }
        self.bytes.extend_from_slice(&width_dvi.to_be_bytes());
        self.bytes.extend_from_slice(&(count as u16).to_be_bytes());
        for &(x, y) in &coords[..count] {
            self.bytes.extend_from_slice(&x.to_be_bytes());
            self.bytes.extend_from_slice(&y.to_be_bytes());
        }
        for &gid in &gids[..count] {
            self.bytes.extend_from_slice(&gid.to_be_bytes());
        }
        self
    }

    /// Appends an XDV `pic_file` (`251`) opcode.
    pub fn pic_file(
        &mut self,
        box_type: u8,
        matrix_16_16: [i32; 6],
        page: i16,
        path: &str,
    ) -> &mut Self {
        self.bytes.push(251);
        self.bytes.push(box_type);
        for v in matrix_16_16 {
            self.bytes.extend_from_slice(&v.to_be_bytes());
        }
        self.bytes.extend_from_slice(&page.to_be_bytes());
        let p = path.as_bytes();
        let len = p.len().min(u16::MAX as usize) as u16;
        self.bytes.extend_from_slice(&len.to_be_bytes());
        self.bytes.extend_from_slice(&p[..usize::from(len)]);
        self
    }

    /// Appends a `POST` (`248`) marker.
    pub fn post(&mut self) -> &mut Self {
        self.bytes.push(248);
        self
    }
}

/// Converts TeX points (`72.27 pt/in`) into DVI/scaled-point units (`65536 sp/pt`).
#[must_use]
pub fn pt_to_sp(pt: f64) -> i32 {
    (pt * (72.27 / 72.0) * 65536.0).round() as i32
}
