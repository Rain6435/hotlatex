//! Streaming DVI and XeTeX XDV-to-[`PageScene`] translator.
//!
//! Emits a complete, validated [`PageScene`] immediately upon encountering each `EOP` (`140`)
//! opcode without waiting for `POST` (`248`) or EOF.

use std::collections::BTreeMap;

use hlx_scene::{
    Color, ContentHash, FillRule, FillStyle, FontDescriptor, FontId, FontStyle, GlyphRun,
    ImageDescriptor, ImageFormat, ImageItem, ItemId, LinkAnnotation, LinkTarget, PageScene,
    PathCmd, PathItem, Point, PositionedGlyph, Rect, ResourceRegistry, SceneItem, SceneKind, Size,
    StrokeStyle, Transform2D,
};
use hlx_span::SpanId;
use hlx_vfs::Vfs;

use crate::asset_resolver::TexAssetResolver;
use crate::error::TexBridgeError;
use crate::media::probe_media;

/// DVI/XDV scaled point conversion fallback (72.0 / 72.27 pt per TeX pt = 1/65536 sp).
const DEFAULT_DVI_TO_PT: f64 = 72.0 / (72.27 * 65536.0);

/// Default page origin offset in points (`1 in = 72 pt` in standard DVI).
const DEFAULT_ORIGIN_PT: (f64, f64) = (72.0, 72.0);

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
    font_id: FontId,
    size_pt: f32,
    color: Option<Color>,
}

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
    color_stack: Vec<Color>,
    items: Vec<SceneItem>,
    next_item_seq: u64,
    saw_preamble: bool,
    saw_post: bool,
    active_link: Option<(Rect, LinkTarget)>,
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
            color_stack: vec![Color::BLACK],
            items: Vec::new(),
            next_item_seq: 1,
            saw_preamble: false,
            saw_post: false,
            active_link: None,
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

    fn current_color(&self) -> Color {
        self.color_stack.last().copied().unwrap_or(Color::BLACK)
    }

    fn active_font_color(&self) -> Color {
        if let Some(fnum) = self.current_font
            && let Some(def) = self.fonts.get(&fnum)
            && let Some(c) = def.color
        {
            return c;
        }
        self.current_color()
    }

    fn ensure_active_font(
        &mut self,
        resources: &mut ResourceRegistry,
    ) -> Result<(FontId, f32), TexBridgeError> {
        if let Some(fnum) = self.current_font
            && let Some(def) = self.fonts.get(&fnum)
        {
            return Ok((def.font_id, def.size_pt));
        }
        let desc = FontDescriptor {
            family_name: "Default".to_owned(),
            postscript_name: "Default".to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"hlx-xdv-default-font"),
            units_per_em: 1000,
        };
        let font_id = resources.register_font(desc)?;
        self.fonts.insert(
            0,
            FontDef {
                font_id,
                size_pt: 10.0,
                color: None,
            },
        );
        self.current_font = Some(0);
        Ok((font_id, 10.0))
    }

    fn alloc_item_id(&mut self) -> ItemId {
        let id = ItemId::from_raw(self.next_item_seq);
        self.next_item_seq = self.next_item_seq.saturating_add(1);
        id
    }

    fn scene_point(&self, h: i64, v: i64) -> Point {
        Point {
            x: canonicalize_zero((h as f64) * self.dvi_to_pt + self.origin_pt.0),
            y: canonicalize_zero((v as f64) * self.dvi_to_pt + self.origin_pt.1),
        }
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
                if width_dvi > 0 && height_dvi > 0 {
                    let origin = self.scene_point(self.regs.h, self.regs.v);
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
                            color: self.current_color(),
                            rule: FillRule::NonZero,
                        }),
                        stroke: None,
                    };
                    let id = self.alloc_item_id();
                    self.items.push(SceneItem::new(
                        id,
                        rect,
                        SpanId::DETACHED,
                        None,
                        SceneKind::Path(path),
                    )?);
                }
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
                self.in_page = true;
                self.regs = DviRegisters::default();
                self.stack.clear();
                self.items.clear();
                self.current_page_size = self.default_page_size;
                self.active_link = None;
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
                self.in_page = false;
                let page_index = self.page_counter;
                self.page_counter = self.page_counter.saturating_add(1);
                let items = std::mem::take(&mut self.items);
                let page = PageScene::new(page_index, self.current_page_size, items, resources)?;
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
                let size_pt = ((f64::from(scale)) * self.dvi_to_pt).max(0.1) as f32;
                let desc = FontDescriptor {
                    family_name: full_name.clone(),
                    postscript_name: full_name.clone(),
                    style: infer_font_style(&full_name),
                    weight: infer_font_weight(&full_name),
                    content_hash: ContentHash::hash_bytes(full_name.as_bytes()),
                    units_per_em: 1000,
                };
                let font_id = resources.register_font(desc)?;
                self.fonts.insert(
                    fnum,
                    FontDef {
                        font_id,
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
            252 => self.parse_xdv_native_font(resources, vfs),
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

    fn emit_single_char(
        &mut self,
        ch: u32,
        advance: bool,
        resources: &mut ResourceRegistry,
    ) -> Result<(), TexBridgeError> {
        let (font_id, size_pt) = self.ensure_active_font(resources)?;
        let adv_pt = size_pt * 0.5;
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let color = self.active_font_color();
        let unicode_cluster = char::from_u32(ch)
            .map(|c| c.to_string())
            .unwrap_or_default();
        let glyph = PositionedGlyph {
            glyph_id: ch,
            x_advance: adv_pt,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster,
        };
        let bbox = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - f64::from(size_pt) * 0.8),
            canonicalize_zero(f64::from(adv_pt.max(0.0))),
            canonicalize_zero(f64::from(size_pt)),
        )?;
        let run = GlyphRun {
            font: font_id,
            font_size_pt: size_pt,
            color,
            origin,
            glyphs: vec![glyph],
        };
        let id = self.alloc_item_id();
        self.items.push(SceneItem::new(
            id,
            bbox,
            SpanId::DETACHED,
            None,
            SceneKind::GlyphRun(run),
        )?);
        if advance {
            let adv_dvi = (f64::from(adv_pt) / self.dvi_to_pt).round() as i64;
            self.regs.h = self.regs.h.saturating_add(adv_dvi);
        }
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
        let mat = matrix_raw.map(|v| canonicalize_zero((f64::from(v)) / 65536.0));
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let transform = Transform2D::new([mat[0], mat[1], mat[2], mat[3], mat[4], mat[5]])
            .unwrap_or(Transform2D::IDENTITY);

        let (format, intrinsic_size, content_hash) =
            resolve_pic_metadata(&path, box_type, page_num, vfs, resolver);
        let image_id = resources.register_image(ImageDescriptor {
            format,
            intrinsic_size,
            content_hash,
        })?;
        let dest_rect = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - intrinsic_size.height),
            canonicalize_zero(intrinsic_size.width),
            canonicalize_zero(intrinsic_size.height),
        )?;
        let bbox = transform.transform_rect(dest_rect);
        let item_id = self.alloc_item_id();
        self.items.push(SceneItem::new(
            item_id,
            bbox,
            SpanId::DETACHED,
            None,
            SceneKind::Image(ImageItem {
                image_id,
                dest_rect,
                transform,
            }),
        )?);
        Ok(StepOutcome::Continue)
    }

    fn parse_xdv_native_font(
        &mut self,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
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

        let size_pt = ((f64::from(size_dvi.abs())) * self.dvi_to_pt).max(0.1) as f32;
        let desc = build_native_font_descriptor(&font_name, face_index, vfs);
        let font_id = resources.register_font(desc)?;
        self.fonts.insert(
            font_num,
            FontDef {
                font_id,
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
        let (font_id, size_pt) = self.ensure_active_font(resources)?;
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let color = self.active_font_color();
        let chars: Vec<char> = unicode_text
            .map(|t| t.chars().collect())
            .unwrap_or_default();

        let count = coords.len().min(gids.len());
        let mut glyphs = Vec::with_capacity(count);
        let mut min_x = origin.x;
        let mut max_x = origin.x;
        let mut min_y = origin.y - f64::from(size_pt) * 0.8;
        let mut max_y = origin.y + f64::from(size_pt) * 0.2;

        for i in 0..count {
            let (xi, yi) = coords[i];
            let next_xi = if i + 1 < count {
                coords[i + 1].0
            } else {
                width_dvi
            };
            let x_adv_pt = (f64::from(next_xi - xi)) * self.dvi_to_pt;
            let x_pos_pt = origin.x + (f64::from(xi)) * self.dvi_to_pt;
            let y_off_pt = (f64::from(yi)) * self.dvi_to_pt;
            min_x = min_x.min(x_pos_pt);
            max_x = max_x.max(x_pos_pt + x_adv_pt.max(0.0));
            min_y = min_y.min(origin.y + y_off_pt - f64::from(size_pt) * 0.8);
            max_y = max_y.max(origin.y + y_off_pt + f64::from(size_pt) * 0.2);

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

        let total_w_pt = (f64::from(width_dvi)) * self.dvi_to_pt;
        if total_w_pt > 0.0 {
            max_x = max_x.max(origin.x + total_w_pt);
        }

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
        let id = self.alloc_item_id();
        self.items.push(SceneItem::new(
            id,
            bbox,
            SpanId::DETACHED,
            None,
            SceneKind::GlyphRun(run),
        )?);
        self.regs.h = self.regs.h.saturating_add(i64::from(width_dvi));
        Ok(())
    }

    fn handle_special(
        &mut self,
        special: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let trimmed = special.trim();
        if let Some(rest) = trimmed.strip_prefix("color push ") {
            if let Some(color) = parse_color_spec(rest.trim()) {
                self.color_stack.push(color);
            }
            return Ok(());
        }
        if trimmed == "color pop" || trimmed == "pdf:ecolor" {
            if self.color_stack.len() > 1 {
                self.color_stack.pop();
            }
            return Ok(());
        }
        if let Some(rest) = trimmed.strip_prefix("pdf:bcolor ") {
            if let Some(color) = parse_pdf_bcolor(rest.trim()) {
                self.color_stack.push(color);
            }
            return Ok(());
        }
        if let Some(rest) = trimmed.strip_prefix("papersize=") {
            if let Some((w_str, h_str)) = rest.split_once(',')
                && let (Some(w), Some(h)) = (parse_tex_dim_pt(w_str), parse_tex_dim_pt(h_str))
                && w > 0.0
                && h > 0.0
            {
                let size = Size::new(w, h)?;
                self.current_page_size = size;
                self.default_page_size = size;
            }
            return Ok(());
        }
        if let Some(rest) = trimmed.strip_prefix("pdf:pagesize ") {
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let mut width = None;
            let mut height = None;
            let mut i = 0;
            while i + 1 < tokens.len() {
                match tokens[i] {
                    "width" => width = parse_tex_dim_pt(tokens[i + 1]),
                    "height" => height = parse_tex_dim_pt(tokens[i + 1]),
                    _ => {}
                }
                i += 1;
            }
            if let (Some(w), Some(h)) = (width, height)
                && w > 0.0
                && h > 0.0
            {
                self.current_page_size = Size::new(w, h)?;
            }
            return Ok(());
        }
        if let Some(rest) = trimmed
            .strip_prefix("pdf:literal ")
            .or_else(|| trimmed.strip_prefix("pdf:code "))
        {
            self.handle_pdf_literal(rest.trim())?;
            return Ok(());
        }
        if let Some(rest) = trimmed
            .strip_prefix("pdf:ann ")
            .or_else(|| trimmed.strip_prefix("pdf:bann "))
        {
            self.handle_pdf_ann(rest.trim(), trimmed.starts_with("pdf:bann "))?;
            return Ok(());
        }
        if trimmed == "pdf:eann" {
            if let Some((rect, target)) = self.active_link.take() {
                let id = self.alloc_item_id();
                self.items.push(SceneItem::new(
                    id,
                    rect,
                    SpanId::DETACHED,
                    None,
                    SceneKind::LinkAnnotation(LinkAnnotation { rect, target }),
                )?);
            }
            return Ok(());
        }
        if let Some(rest) = trimmed
            .strip_prefix("pdf:image ")
            .or_else(|| trimmed.strip_prefix("pdf:box "))
        {
            self.handle_pdf_image_special(rest.trim(), resources, vfs, resolver)?;
        }
        Ok(())
    }

    fn handle_pdf_literal(&mut self, literal: &str) -> Result<(), TexBridgeError> {
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let tokens: Vec<&str> = literal.split_whitespace().collect();
        let mut num_stack: Vec<f64> = Vec::new();
        let mut commands: Vec<PathCmd> = Vec::new();
        let mut stroke_color = self.current_color();
        let mut fill_color = self.current_color();
        let mut line_width = 0.5f64;

        for tok in tokens {
            if let Ok(v) = tok.parse::<f64>() {
                if v.is_finite() {
                    num_stack.push(v);
                }
                continue;
            }
            match tok {
                "m" if num_stack.len() >= 2 => {
                    let y = num_stack.pop().unwrap_or(0.0);
                    let x = num_stack.pop().unwrap_or(0.0);
                    commands.push(PathCmd::MoveTo(Point {
                        x: origin.x + x,
                        y: origin.y - y,
                    }));
                    num_stack.clear();
                }
                "l" if num_stack.len() >= 2 => {
                    let y = num_stack.pop().unwrap_or(0.0);
                    let x = num_stack.pop().unwrap_or(0.0);
                    commands.push(PathCmd::LineTo(Point {
                        x: origin.x + x,
                        y: origin.y - y,
                    }));
                    num_stack.clear();
                }
                "c" if num_stack.len() >= 6 => {
                    let y3 = num_stack.pop().unwrap_or(0.0);
                    let x3 = num_stack.pop().unwrap_or(0.0);
                    let y2 = num_stack.pop().unwrap_or(0.0);
                    let x2 = num_stack.pop().unwrap_or(0.0);
                    let y1 = num_stack.pop().unwrap_or(0.0);
                    let x1 = num_stack.pop().unwrap_or(0.0);
                    commands.push(PathCmd::CubicTo {
                        ctrl1: Point {
                            x: origin.x + x1,
                            y: origin.y - y1,
                        },
                        ctrl2: Point {
                            x: origin.x + x2,
                            y: origin.y - y2,
                        },
                        to: Point {
                            x: origin.x + x3,
                            y: origin.y - y3,
                        },
                    });
                    num_stack.clear();
                }
                "re" if num_stack.len() >= 4 => {
                    let h = num_stack.pop().unwrap_or(0.0);
                    let w = num_stack.pop().unwrap_or(0.0);
                    let y = num_stack.pop().unwrap_or(0.0);
                    let x = num_stack.pop().unwrap_or(0.0);
                    let p0 = Point {
                        x: origin.x + x,
                        y: origin.y - y,
                    };
                    let p1 = Point {
                        x: p0.x + w,
                        y: p0.y,
                    };
                    let p2 = Point {
                        x: p0.x + w,
                        y: p0.y - h,
                    };
                    let p3 = Point {
                        x: p0.x,
                        y: p0.y - h,
                    };
                    commands.push(PathCmd::MoveTo(p0));
                    commands.push(PathCmd::LineTo(p1));
                    commands.push(PathCmd::LineTo(p2));
                    commands.push(PathCmd::LineTo(p3));
                    commands.push(PathCmd::Close);
                    num_stack.clear();
                }
                "h" => {
                    commands.push(PathCmd::Close);
                    num_stack.clear();
                }
                "w" if !num_stack.is_empty() => {
                    line_width = num_stack.pop().unwrap_or(0.5).max(0.0);
                    num_stack.clear();
                }
                "rg" if num_stack.len() >= 3 => {
                    let b = num_stack.pop().unwrap_or(0.0);
                    let g = num_stack.pop().unwrap_or(0.0);
                    let r = num_stack.pop().unwrap_or(0.0);
                    fill_color = rgb_floats_to_color(r, g, b);
                    num_stack.clear();
                }
                "RG" if num_stack.len() >= 3 => {
                    let b = num_stack.pop().unwrap_or(0.0);
                    let g = num_stack.pop().unwrap_or(0.0);
                    let r = num_stack.pop().unwrap_or(0.0);
                    stroke_color = rgb_floats_to_color(r, g, b);
                    num_stack.clear();
                }
                "g" if !num_stack.is_empty() => {
                    let level = num_stack.pop().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
                    fill_color = Color::Gray(level);
                    num_stack.clear();
                }
                "G" if !num_stack.is_empty() => {
                    let level = num_stack.pop().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
                    stroke_color = Color::Gray(level);
                    num_stack.clear();
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                    if matches!(tok, "s" | "b" | "b*") {
                        commands.push(PathCmd::Close);
                    }
                    let fill = if matches!(tok, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*") {
                        let rule = if matches!(tok, "f*" | "B*" | "b*") {
                            FillRule::EvenOdd
                        } else {
                            FillRule::NonZero
                        };
                        Some(FillStyle {
                            color: fill_color,
                            rule,
                        })
                    } else {
                        None
                    };
                    let stroke = if matches!(tok, "S" | "s" | "B" | "B*" | "b" | "b*") {
                        Some(StrokeStyle::solid(stroke_color, line_width)?)
                    } else {
                        None
                    };
                    let path_cmds = std::mem::take(&mut commands);
                    let path = PathItem {
                        commands: path_cmds,
                        fill,
                        stroke,
                    };
                    if let Some(bbox) = path.bounds()? {
                        let id = self.alloc_item_id();
                        self.items.push(SceneItem::new(
                            id,
                            bbox,
                            SpanId::DETACHED,
                            None,
                            SceneKind::Path(path),
                        )?);
                    }
                    num_stack.clear();
                }
                _ => {
                    num_stack.clear();
                }
            }
        }
        Ok(())
    }

    fn handle_pdf_ann(&mut self, spec: &str, is_begin: bool) -> Result<(), TexBridgeError> {
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let width = extract_dim_param(spec, "width").unwrap_or(72.0).max(0.0);
        let height = extract_dim_param(spec, "height").unwrap_or(12.0).max(0.0);
        let depth = extract_dim_param(spec, "depth").unwrap_or(0.0).max(0.0);

        let rect = if let Some(r) = extract_pdf_rect(spec) {
            r
        } else {
            Rect::new(
                canonicalize_zero(origin.x),
                canonicalize_zero(origin.y - height),
                canonicalize_zero(width),
                canonicalize_zero(height + depth),
            )?
        };

        let target = if let Some(uri) = extract_pdf_paren_string(spec, "/URI") {
            LinkTarget::ExternalUri(uri)
        } else if let Some(dest) = extract_pdf_paren_string(spec, "/Dest") {
            LinkTarget::NamedDest(dest)
        } else {
            return Ok(());
        };

        if is_begin {
            self.active_link = Some((rect, target));
        } else {
            let id = self.alloc_item_id();
            self.items.push(SceneItem::new(
                id,
                rect,
                SpanId::DETACHED,
                None,
                SceneKind::LinkAnnotation(LinkAnnotation { rect, target }),
            )?);
        }
        Ok(())
    }

    fn handle_pdf_image_special(
        &mut self,
        spec: &str,
        resources: &mut ResourceRegistry,
        vfs: Option<&Vfs>,
        resolver: Option<&mut TexAssetResolver>,
    ) -> Result<(), TexBridgeError> {
        let Some(path) = extract_pdf_paren_string(spec, "filename")
            .or_else(|| extract_quoted_arg(spec, "filename"))
            .or_else(|| extract_unquoted_filename(spec))
        else {
            return Ok(());
        };
        let origin = self.scene_point(self.regs.h, self.regs.v);
        let (format, mut intrinsic_size, content_hash) =
            resolve_pic_metadata(&path, 0, 1, vfs, resolver);
        if let Some(w) = extract_dim_param(spec, "width") {
            intrinsic_size.width = w.max(0.0);
        }
        if let Some(h) = extract_dim_param(spec, "height") {
            intrinsic_size.height = h.max(0.0);
        }
        let image_id = resources.register_image(ImageDescriptor {
            format,
            intrinsic_size,
            content_hash,
        })?;
        let dest_rect = Rect::new(
            canonicalize_zero(origin.x),
            canonicalize_zero(origin.y - intrinsic_size.height),
            canonicalize_zero(intrinsic_size.width),
            canonicalize_zero(intrinsic_size.height),
        )?;
        let id = self.alloc_item_id();
        self.items.push(SceneItem::new(
            id,
            dest_rect,
            SpanId::DETACHED,
            None,
            SceneKind::Image(ImageItem {
                image_id,
                dest_rect,
                transform: Transform2D::IDENTITY,
            }),
        )?);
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

fn rgb_floats_to_color(r: f64, g: f64, b: f64) -> Color {
    let to_u8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::rgb8(to_u8(r), to_u8(g), to_u8(b))
}

fn parse_color_spec(spec: &str) -> Option<Color> {
    let parts: Vec<&str> = spec.split_whitespace().collect();
    match parts.as_slice() {
        ["rgb", r, g, b] => Some(rgb_floats_to_color(
            r.parse().ok()?,
            g.parse().ok()?,
            b.parse().ok()?,
        )),
        ["cmyk", c, m, y, k] => Color::cmyk(
            c.parse::<f32>().ok()?.clamp(0.0, 1.0),
            m.parse::<f32>().ok()?.clamp(0.0, 1.0),
            y.parse::<f32>().ok()?.clamp(0.0, 1.0),
            k.parse::<f32>().ok()?.clamp(0.0, 1.0),
        )
        .ok(),
        ["gray", g] => Color::gray(g.parse::<f32>().ok()?.clamp(0.0, 1.0)).ok(),
        ["black"] => Some(Color::BLACK),
        ["white"] => Some(Color::WHITE),
        ["red"] => Some(Color::rgb8(255, 0, 0)),
        ["green"] => Some(Color::rgb8(0, 128, 0)),
        ["blue"] => Some(Color::rgb8(0, 0, 255)),
        _ => None,
    }
}

fn parse_pdf_bcolor(spec: &str) -> Option<Color> {
    let stripped = spec.trim_start_matches('[').trim_end_matches(']');
    let nums: Vec<f64> = stripped
        .split_whitespace()
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    match nums.as_slice() {
        [g] => Color::gray((*g as f32).clamp(0.0, 1.0)).ok(),
        [r, g, b] => Some(rgb_floats_to_color(*r, *g, *b)),
        [c, m, y, k] => Color::cmyk(
            (*c as f32).clamp(0.0, 1.0),
            (*m as f32).clamp(0.0, 1.0),
            (*y as f32).clamp(0.0, 1.0),
            (*k as f32).clamp(0.0, 1.0),
        )
        .ok(),
        _ => None,
    }
}

fn parse_tex_dim_pt(raw: &str) -> Option<f64> {
    let s = raw.trim();
    let units: &[(&str, f64)] = &[
        ("pt", 72.0 / 72.27),
        ("bp", 1.0),
        ("in", 72.0),
        ("cm", 72.0 / 2.54),
        ("mm", 72.0 / 25.4),
        ("sp", 72.0 / (72.27 * 65536.0)),
    ];
    for &(suffix, factor) in units {
        if let Some(num) = s.strip_suffix(suffix) {
            let val: f64 = num.trim().parse().ok()?;
            return if val.is_finite() {
                Some(val * factor)
            } else {
                None
            };
        }
    }
    let val: f64 = s.parse().ok()?;
    if val.is_finite() { Some(val) } else { None }
}

fn extract_dim_param(spec: &str, key: &str) -> Option<f64> {
    let idx = spec.find(key)?;
    let rest = spec.get(idx + key.len()..)?.trim_start();
    let token = rest.split_whitespace().next()?;
    parse_tex_dim_pt(token)
}

fn extract_pdf_paren_string(spec: &str, key: &str) -> Option<String> {
    let idx = spec.find(key)?;
    let rest = spec.get(idx + key.len()..)?.trim_start();
    let after_open = rest.strip_prefix('(')?;
    let mut depth = 1usize;
    let mut out = String::new();
    for ch in after_open.chars() {
        match ch {
            '(' => {
                depth += 1;
                out.push(ch);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(out);
                }
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    None
}

fn extract_quoted_arg(spec: &str, key: &str) -> Option<String> {
    let idx = spec.find(key)?;
    let rest = spec.get(idx + key.len()..)?.trim_start();
    let after_quote = rest.strip_prefix('"')?;
    let end = after_quote.find('"')?;
    Some(after_quote[..end].to_owned())
}

fn extract_unquoted_filename(spec: &str) -> Option<String> {
    let idx = spec.find("filename")?;
    let rest = spec.get(idx + "filename".len()..)?.trim_start();
    let token = rest.split_whitespace().next()?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_owned())
    }
}

fn extract_pdf_rect(spec: &str) -> Option<Rect> {
    let idx = spec.find("/Rect")?;
    let rest = spec.get(idx + "/Rect".len()..)?.trim_start();
    let after_open = rest.strip_prefix('[')?;
    let close = after_open.find(']')?;
    let nums: Vec<f64> = after_open[..close]
        .split_whitespace()
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 {
        let min_x = nums[0].min(nums[2]);
        let max_x = nums[0].max(nums[2]);
        let min_y = nums[1].min(nums[3]);
        let max_y = nums[1].max(nums[3]);
        Rect::from_min_max(min_x, min_y, max_x, max_y).ok()
    } else {
        None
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
            && let Some(asset) = res.resolve_read(path, None, vfs)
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
