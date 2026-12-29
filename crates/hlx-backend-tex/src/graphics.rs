//! Per-page graphics interpreter lowering colour, `pdf:literal` and transform specials into
//! nested [`SceneItem`]s.
//!
//! The model follows `xdvipdfmx`, which treats a page as one PDF content stream plus two stacks
//! that live outside it:
//!
//! - the **graphics state** (`q`/`Q`), shared by literals, `pdf:btrans` and `pdf:bcontent`;
//! - the **colour stack** (`color push`/`color pop`);
//! - the **coordinate stack** (`pdf:bcontent`/`pdf:econtent`), which moves the origin TeX material
//!   is measured from.
//!
//! PGF deliberately interleaves these (`q ... cm q` + `econtent` + `bcontent`), so they must not be
//! folded into a single stack.
//!
//! Coordinates are stored in scene space (top-left origin, Y down). Pure translations move the
//! literal origin; every other `cm` opens a [`GroupItem`].

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use crate::specials::DestinationTable;
use hlx_backend::{Diagnostic, DiagnosticCode, Severity};
use hlx_scene::{
    BlendMode, Color, Compositing, FillRule, FillStyle, GroupItem, ImageItem, ItemId, LineCap,
    LineJoin, LinkAnnotation, LinkBorder, LinkTarget, MAX_GROUP_DEPTH, PathCmd, PathItem, Point,
    Rect, SceneError, SceneItem, SceneKind, Size, SpanId, StrokeStyle, Transform2D,
};

use crate::pdf_literal::{Operand, Token, parse_number, tokenize};
use crate::pdf_objects::{
    Entries, Form, FormBox, PdfObjects, Pictures, find_entry, merge_entries, number, parse_entries,
    split_reference, write_entries,
};
use crate::specials::{dim_option, parse_transform_options, rgb_floats_to_color, split_command};

/// Maximum depth of the graphics-state, colour and coordinate stacks.
pub(crate) const MAX_STACK_DEPTH: usize = 128;

/// Largest coordinate or matrix entry accepted before geometry is dropped as malformed.
const MAX_MAGNITUDE: f64 = 1e9;

/// Decimal grid (`1e-6 pt`) that lowered literal geometry is snapped to.
const CANON_SCALE: f64 = 1e6;

/// Vertical gap (pt) below which consecutive link content counts as the same line.
const LINK_LINE_GAP_PT: f64 = 1.0;

/// Maximum depth of `pdf:bxobj` inside another.
const MAX_FORM_DEPTH: usize = 8;

/// How far something reaches out of a form (pt) before the form is clipped.
const BOX_TOLERANCE: f64 = 0.01;

/// Items of a page. A few bytes of TeX source can ask for millions, which nobody could look at.
const MAX_PAGE_ITEMS: usize = 500_000;

/// Problems that are reported for a document.
const MAX_WARNINGS: usize = 1000;

/// Non-fatal problem found while lowering XDV specials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdvWarning {
    /// 0-based page the special appeared on.
    pub page_index: u32,
    /// Human-readable description.
    pub message: String,
}

impl XdvWarning {
    pub(crate) fn to_diagnostic(&self) -> Diagnostic {
        Diagnostic::new(
            Severity::Warning,
            DiagnosticCode::LayoutWarning,
            SpanId::DETACHED,
            None,
            format!("page {}: {}", self.page_index + 1, self.message),
            None,
        )
    }
}

/// Snaps `value` to the canonical grid and normalizes `-0.0`.
pub(crate) fn canon(value: f64) -> f64 {
    let snapped = (value * CANON_SCALE).round() / CANON_SCALE;
    if snapped == 0.0 { 0.0 } else { snapped }
}

fn canon_point(x: f64, y: f64) -> Point {
    Point {
        x: canon(x),
        y: canon(y),
    }
}

fn in_range(values: &[f64]) -> bool {
    values
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_MAGNITUDE)
}

#[derive(Debug, Clone)]
struct GraphicsState {
    fill: Color,
    stroke: Color,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f64,
    dash_array: Vec<f64>,
    dash_phase: f64,
    fill_opacity: f32,
    stroke_opacity: f32,
    blend_mode: BlendMode,
    /// Operators that select a pattern in place of `fill`.
    fill_pattern: Option<String>,
    mask: Option<SoftMask>,
    /// Scene position of the literal user-space origin inside the innermost open group.
    origin: Point,
}

/// Soft mask of an `ExtGState`, in the coordinates that were in effect when it was set.
#[derive(Debug, Clone)]
struct SoftMask {
    name: String,
    origin: Point,
    open_groups: usize,
}

impl GraphicsState {
    fn new(origin: Point) -> Self {
        Self {
            fill: Color::BLACK,
            stroke: Color::BLACK,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Vec::new(),
            dash_phase: 0.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            blend_mode: BlendMode::Normal,
            fill_pattern: None,
            mask: None,
            origin,
        }
    }
}

#[derive(Debug, Clone)]
struct SavedState {
    state: GraphicsState,
    open_groups: usize,
    color_depth: usize,
}

#[derive(Debug, Clone)]
struct OpenGroup {
    transform: Transform2D,
    clip: Option<(Vec<PathCmd>, FillRule)>,
    opacity: f32,
    compositing: Compositing,
    children: Vec<SceneItem>,
}

#[derive(Debug, Clone)]
struct ActiveLink {
    target: LinkTarget,
    border: Option<LinkBorder>,
    rects: Vec<Rect>,
}

/// Graphics interpreter for the page currently being translated.
#[derive(Debug, Clone)]
pub(crate) struct PageGraphics {
    page_index: u32,
    page_width: f64,
    page_height: f64,
    state: GraphicsState,
    saved: Vec<SavedState>,
    saved_overflow: usize,
    colors: Vec<Color>,
    colors_overflow: usize,
    coords: Vec<Point>,
    coords_overflow: usize,
    groups: Vec<OpenGroup>,
    items: Vec<SceneItem>,
    /// Items of the page so far, also in groups and forms.
    item_count: usize,
    path: Vec<PathCmd>,
    subpath_start: Option<Point>,
    current_point: Option<Point>,
    pending_clip: Option<FillRule>,
    link: Option<ActiveLink>,
    next_item_seq: u64,
    /// Colour of the page itself, unless it is white.
    background: Option<Color>,
    /// Quarter turns clockwise with which a viewer shows this page.
    turns: u8,
    warnings: Vec<XdvWarning>,
    /// Messages of [`Self::warn_once`] so far.
    reported: BTreeSet<String>,
    pub(crate) objects: PdfObjects,
    /// Dictionaries that the rest of the page defines, once it has a form.
    outlook: Option<PdfObjects>,
    /// Resources of the page or form.
    pub(crate) pdf_resources: Entries,
    form: Option<Box<OpenForm>>,
}

/// Form between `pdf:bxobj` and `pdf:exobj`, whose drawing goes to its own [`PageGraphics`].
#[derive(Debug, Clone)]
struct OpenForm {
    name: String,
    bounds: FormBox,
    content: String,
    has_shading: bool,
    /// Graphics of the page or form around this one.
    outer: PageGraphics,
}

impl PageGraphics {
    pub(crate) fn new() -> Self {
        let origin = Point::ZERO;
        Self {
            page_index: 0,
            page_width: 0.0,
            page_height: 0.0,
            state: GraphicsState::new(origin),
            saved: Vec::new(),
            saved_overflow: 0,
            colors: Vec::new(),
            colors_overflow: 0,
            coords: vec![origin],
            coords_overflow: 0,
            groups: Vec::new(),
            items: Vec::new(),
            item_count: 0,
            path: Vec::new(),
            subpath_start: None,
            current_point: None,
            pending_clip: None,
            link: None,
            next_item_seq: 1,
            background: None,
            turns: 0,
            warnings: Vec::new(),
            reported: BTreeSet::new(),
            objects: PdfObjects::default(),
            outlook: None,
            pdf_resources: Entries::new(),
            form: None,
        }
    }

    /// Starts a fresh page, keeping only the colour stack, warnings and item numbering.
    pub(crate) fn begin_page(&mut self, page_index: u32, size: Size) {
        let next_item_seq = self.next_item_seq;
        let warnings = std::mem::take(&mut self.warnings);
        let colors = std::mem::take(&mut self.colors);
        let objects = std::mem::take(&mut self.objects);
        let reported = std::mem::take(&mut self.reported);
        let background = self.background;
        // Unlike PDF, `xdvipdfmx` applies `pdf:put @resources` to all pages that follow.
        let pdf_resources = std::mem::take(&mut self.pdf_resources);
        let origin = Point {
            x: 0.0,
            y: size.height,
        };
        *self = Self {
            page_index,
            page_width: size.width,
            page_height: size.height,
            state: GraphicsState::new(origin),
            colors,
            coords: vec![origin],
            next_item_seq,
            warnings,
            reported,
            background,
            objects,
            pdf_resources,
            ..Self::new()
        };
        self.apply_color(self.colors.last().copied().unwrap_or(Color::BLACK));
    }

    /// Re-anchors the bottom-left page origin after a mid-page `pdf:pagesize`.
    pub(crate) fn set_page_size(&mut self, size: Size) {
        let dy = size.height - self.page_height;
        self.page_width = size.width;
        self.page_height = size.height;
        self.state.origin.y += dy;
        for saved in &mut self.saved {
            saved.state.origin.y += dy;
        }
        for origin in &mut self.coords {
            origin.y += dy;
        }
    }

    /// Closes everything still open and returns the finished page items.
    ///
    /// Unbalanced graphics state never leaks into the next page: groups are closed, and colours
    /// pushed inside an unclosed state are popped. Colours pushed at page level carry over, as in
    /// `xdvipdfmx`, because LaTeX relies on that for `\color` and for text broken across pages.
    pub(crate) fn end_page(&mut self) -> Vec<SceneItem> {
        while self.form.is_some() {
            self.warn("closed a form at the end of the page".to_owned());
            self.end_form("");
        }
        let mut items = self.close_all();
        if let Some(background) = self.background.and_then(|color| self.whole_page(color)) {
            items.insert(0, background);
        }
        items
    }

    /// Takes the angle in degrees by which a viewer turns this page, as PDF writes it.
    pub(crate) fn set_page_turn(&mut self, angle: &str) {
        let angle = angle.trim().parse::<i32>().ok();
        let turns = angle.filter(|angle| angle % 90 == 0);
        let turns = turns.and_then(|angle| u8::try_from(angle.rem_euclid(360) / 90).ok());
        match turns {
            Some(turns) => self.turns = turns,
            None => self.warn("ignored a page rotation that is no quarter turn".to_owned()),
        }
    }

    /// Lays a finished page out as a viewer shows it. A page of the scene has no rotation of its
    /// own, so its size and contents change instead.
    pub(crate) fn turn_page(
        &mut self,
        items: Vec<SceneItem>,
        size: Size,
        page_index: u32,
        destinations: &mut DestinationTable,
    ) -> (Vec<SceneItem>, Size) {
        let Size { width, height } = size;
        let (matrix, turned) = match self.turns {
            1 => ([0.0, 1.0, -1.0, 0.0, height, 0.0], (height, width)),
            2 => ([-1.0, 0.0, 0.0, -1.0, width, height], (width, height)),
            3 => ([0.0, -1.0, 1.0, 0.0, 0.0, width], (height, width)),
            _ => return (items, size),
        };
        let (Ok(transform), Ok(turned)) = (Transform2D::new(matrix), Size::new(turned.0, turned.1))
        else {
            return (items, size);
        };
        let is_link = |item: &SceneItem| matches!(item.kind, SceneKind::LinkAnnotation(_));
        let (mut links, children): (Vec<_>, Vec<_>) = items.into_iter().partition(is_link);
        for item in &mut links {
            item.bbox = transform.transform_rect(item.bbox);
            if let SceneKind::LinkAnnotation(link) = &mut item.kind {
                link.rect = transform.transform_rect(link.rect);
            }
        }
        for (page, top) in destinations.values_mut() {
            if *page == page_index {
                // Only the height is known, which says nothing about a page on its side.
                let is_upside_down = self.turns == 2;
                *top = if is_upside_down { height - *top } else { 0.0 };
            }
        }
        let id = self.alloc_item_id();
        let group = GroupItem {
            transform,
            clip: None,
            clip_rule: FillRule::NonZero,
            opacity: 1.0,
            compositing: Compositing::default(),
            children,
        };
        match SceneItem::group(id, SpanId::DETACHED, None, group) {
            Ok(item) => links.insert(0, item),
            Err(error) => self.warn(format!("a page cannot be turned: {error}")),
        }
        (links, turned)
    }

    /// Sets the colour of this page and those that follow.
    pub(crate) fn set_background(&mut self, color: Color) {
        self.background = Some(color).filter(|color| *color != Color::WHITE);
    }

    fn whole_page(&mut self, color: Color) -> Option<SceneItem> {
        let area = Rect::new(0.0, 0.0, self.page_width, self.page_height).ok()?;
        let corner = |x: f64, y: f64| Point { x, y };
        let path = PathItem {
            commands: vec![
                PathCmd::MoveTo(corner(0.0, 0.0)),
                PathCmd::LineTo(corner(area.max_x(), 0.0)),
                PathCmd::LineTo(corner(area.max_x(), area.max_y())),
                PathCmd::LineTo(corner(0.0, area.max_y())),
                PathCmd::Close,
            ],
            fill: Some(FillStyle {
                color,
                rule: FillRule::NonZero,
            }),
            stroke: None,
        };
        let id = self.alloc_item_id();
        SceneItem::new(id, area, SpanId::DETACHED, None, SceneKind::Path(path)).ok()
    }

    fn close_all(&mut self) -> Vec<SceneItem> {
        if !self.saved.is_empty() {
            self.warn(format!(
                "{} unbalanced graphics state save(s) closed at end of page",
                self.saved.len() + self.saved_overflow
            ));
        }
        self.end_link();
        while !self.groups.is_empty() {
            self.close_group();
        }
        if let Some(outermost) = self.saved.first() {
            self.colors.truncate(outermost.color_depth);
        }
        self.saved.clear();
        self.colors_overflow = 0;
        self.path.clear();
        std::mem::take(&mut self.items)
    }

    pub(crate) fn warnings(&self) -> &[XdvWarning] {
        &self.warnings
    }

    /// Records a warning once per page and message.
    pub(crate) fn warn(&mut self, message: String) {
        let warning = XdvWarning {
            page_index: self.page_index,
            message,
        };
        if self.warnings.len() < MAX_WARNINGS && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    /// Records a warning once per document and message.
    pub(crate) fn warn_once(&mut self, message: String) {
        if self.reported.insert(message.clone()) {
            self.warn(message);
        }
    }

    /// Scene position of the origin of PDF coordinates, inside the innermost open group.
    pub(crate) fn user_origin(&self) -> Point {
        self.state.origin
    }

    pub(crate) fn fill_color(&self) -> Color {
        self.state.fill
    }

    /// Maps an absolute TeX position into the coordinate frame of the innermost open group.
    pub(crate) fn place(&self, raw: Point) -> Point {
        let coord = self.coord_origin();
        if coord == self.state.origin {
            return raw;
        }
        canon_point(
            raw.x + self.state.origin.x - coord.x,
            raw.y + self.state.origin.y - coord.y,
        )
    }

    fn coord_origin(&self) -> Point {
        self.coords.last().copied().unwrap_or(Point::ZERO)
    }

    /// Offset of `cursor` from the literal origin, i.e. the shift for cursor-anchored specials.
    fn cursor_shift(&self, cursor: Point) -> Point {
        let coord = self.coord_origin();
        Point {
            x: cursor.x - coord.x,
            y: cursor.y - coord.y,
        }
    }

    // ----- Items and groups ------------------------------------------------------------------

    fn alloc_item_id(&mut self) -> ItemId {
        let id = ItemId::from_raw(self.next_item_seq);
        self.next_item_seq = self.next_item_seq.saturating_add(1);
        id
    }

    /// Counts another item, or returns `false` if the page is full.
    fn has_space(&mut self) -> bool {
        let has_space = self.item_count < MAX_PAGE_ITEMS;
        if has_space {
            self.item_count += 1;
        } else {
            self.warn(format!(
                "left out the rest of a page with more than {MAX_PAGE_ITEMS} items"
            ));
        }
        has_space
    }

    /// Appends `kind` to the innermost open group, dropping (with a warning) invalid geometry.
    pub(crate) fn push(&mut self, bbox: Rect, kind: SceneKind) {
        self.push_with_opacity(bbox, kind, self.state.fill_opacity);
    }

    fn push_with_opacity(&mut self, bbox: Rect, kind: SceneKind, opacity: f32) {
        if !in_range(&[bbox.x, bbox.y, bbox.width, bbox.height]) {
            self.warn("dropped an item with out-of-range geometry".to_owned());
            return;
        }
        if !self.has_space() {
            return;
        }
        let id = self.alloc_item_id();
        match SceneItem::new(id, bbox, SpanId::DETACHED, None, kind) {
            Ok(item) => {
                self.track_link(bbox);
                let group = GroupItem {
                    transform: Transform2D::IDENTITY,
                    clip: None,
                    clip_rule: FillRule::NonZero,
                    opacity,
                    compositing: Compositing {
                        blend_mode: self.state.blend_mode,
                        ..Compositing::default()
                    },
                    children: vec![item],
                };
                if group.is_layer() {
                    self.push_group(group);
                } else {
                    self.items_mut().extend(group.children);
                }
            }
            Err(err) => self.warn(format!("dropped an invalid item: {err}")),
        }
    }

    fn push_item(&mut self, item: SceneItem) {
        self.items_mut().push(item);
    }

    /// Items of the innermost open group, or else of the page.
    fn items_mut(&mut self) -> &mut Vec<SceneItem> {
        match self.groups.last_mut() {
            Some(group) => &mut group.children,
            None => &mut self.items,
        }
    }

    /// Number of groups that belong to enclosing saved states and must not be modified.
    fn group_floor(&self) -> usize {
        self.saved.last().map_or(0, |saved| saved.open_groups)
    }

    /// Returns the innermost group if it is still empty, unclipped and owned by this state level.
    fn reusable_group(&mut self) -> Option<&mut OpenGroup> {
        // A soft mask keeps the coordinates of the group in which it was set.
        let mask_floor = self.state.mask.as_ref().map_or(0, |mask| mask.open_groups);
        if self.groups.len() <= self.group_floor().max(mask_floor) {
            return None;
        }
        self.groups
            .last_mut()
            .filter(|group| group.children.is_empty() && group.clip.is_none())
    }

    fn open_group(&mut self, transform: Transform2D, clip: Option<(Vec<PathCmd>, FillRule)>) {
        if self.groups.len() >= MAX_GROUP_DEPTH {
            self.warn(format!(
                "transform or clip ignored: nesting exceeds {MAX_GROUP_DEPTH} levels"
            ));
            return;
        }
        self.groups.push(OpenGroup {
            transform,
            clip,
            opacity: 1.0,
            compositing: Compositing::default(),
            children: Vec::new(),
        });
    }

    /// Starts a form whose dictionary has the entry `/Group`, until the graphics state is restored.
    /// The opacity and blend mode then apply to the form as a whole.
    pub(crate) fn begin_layer(&mut self, group: &str) {
        let compositing = self.layer_compositing(group);
        let opacity = self.state.fill_opacity;
        let depth = self.groups.len();
        self.open_group(Transform2D::IDENTITY, None);
        if let Some(layer) = self.groups.get_mut(depth) {
            layer.opacity = opacity;
            layer.compositing = compositing;
            self.state.fill_opacity = 1.0;
            self.state.stroke_opacity = 1.0;
            self.state.blend_mode = BlendMode::Normal;
        }
    }

    /// Reads the `/Group` of a form that is drawn in the current state.
    fn layer_compositing(&self, group: &str) -> Compositing {
        let entries = self.objects.entries(group).unwrap_or_default();
        let is_set = |key| find_entry(&entries, key) == Some("true");
        Compositing {
            blend_mode: self.state.blend_mode,
            isolated: is_set("I"),
            knockout: is_set("K"),
            grouped: true,
        }
    }

    fn close_group(&mut self) {
        let Some(group) = self.groups.pop() else {
            return;
        };
        if group.children.is_empty() {
            return;
        }
        let (clip, clip_rule) = match group.clip {
            Some((commands, rule)) => (Some(commands), rule),
            None => (None, FillRule::NonZero),
        };
        self.push_group(GroupItem {
            transform: group.transform,
            clip,
            clip_rule,
            opacity: group.opacity,
            compositing: group.compositing,
            children: group.children,
        });
    }

    fn push_group(&mut self, group: GroupItem) {
        let id = self.alloc_item_id();
        match SceneItem::group(id, SpanId::DETACHED, None, group) {
            Ok(item)
                if in_range(&[item.bbox.x, item.bbox.y, item.bbox.width, item.bbox.height]) =>
            {
                self.push_item(item);
            }
            Ok(_) => self.warn("dropped a group with out-of-range geometry".to_owned()),
            Err(err) => self.warn(format!("dropped an invalid group: {err}")),
        }
    }

    // ----- Graphics state --------------------------------------------------------------------

    pub(crate) fn save(&mut self) {
        if self.saved.len() >= MAX_STACK_DEPTH {
            self.saved_overflow += 1;
            self.warn(format!(
                "graphics state stack exceeds {MAX_STACK_DEPTH} levels"
            ));
            return;
        }
        self.saved.push(SavedState {
            state: self.state.clone(),
            open_groups: self.groups.len(),
            color_depth: self.colors.len(),
        });
    }

    pub(crate) fn restore(&mut self) {
        if self.saved_overflow > 0 {
            self.saved_overflow -= 1;
            return;
        }
        let Some(saved) = self.saved.pop() else {
            self.warn("ignored a graphics state restore without a matching save".to_owned());
            return;
        };
        while self.groups.len() > saved.open_groups {
            self.close_group();
        }
        self.state = saved.state;
    }

    /// Concatenates the PDF matrix `m`, given relative to `cursor`.
    pub(crate) fn concat_at(&mut self, m: [f64; 6], cursor: Point) {
        let shift = self.cursor_shift(cursor);
        let [a, b, c, d, e, f] = m.map(number);
        self.write_at(shift, &format!("{a} {b} {c} {d} {e} {f} cm"));
        self.concat(m, shift);
    }

    /// Starts a `pdf:btrans` or similar, which ends with [`Self::end_transform`].
    pub(crate) fn begin_transform(&mut self) {
        self.write("q");
        self.save();
    }

    pub(crate) fn end_transform(&mut self) {
        self.write("Q");
        self.restore();
    }

    fn concat(&mut self, m: [f64; 6], shift: Point) {
        let [a, b, c, d, e, f] = m;
        if !in_range(&m) {
            self.warn("ignored a transform with out-of-range entries".to_owned());
            return;
        }
        if [a, b, c, d] == [1.0, 0.0, 0.0, 1.0] {
            let origin = Point {
                x: self.state.origin.x + e,
                y: self.state.origin.y - f,
            };
            if in_range(&[origin.x, origin.y]) {
                self.state.origin = origin;
            } else {
                self.warn("ignored an out-of-range translation".to_owned());
            }
            return;
        }
        let scene = scene_matrix(
            m,
            Point {
                x: self.state.origin.x + shift.x,
                y: self.state.origin.y + shift.y,
            },
        );
        if let Some(group) = self.reusable_group() {
            let merged = Transform2D(group.transform.multiply(&scene).as_array().map(canon));
            if in_range(&merged.as_array()) {
                group.transform = merged;
            } else {
                self.warn("ignored an out-of-range transform".to_owned());
            }
            return;
        }
        self.open_group(scene, None);
    }

    /// `pdf:bcontent`: saves the state and makes `cursor` the origin for literals and TeX material.
    pub(crate) fn begin_content(&mut self, cursor: Point) {
        let shift = self.cursor_shift(cursor);
        self.write(&format!(
            "q 1 0 0 1 {} {} cm",
            number(shift.x),
            number(-shift.y)
        ));
        let aligned = self.state.origin == self.coord_origin();
        self.save();
        self.state.origin = if aligned {
            cursor
        } else {
            canon_point(self.state.origin.x + shift.x, self.state.origin.y + shift.y)
        };
        if self.coords.len() > MAX_STACK_DEPTH {
            self.coords_overflow += 1;
        } else {
            self.coords.push(cursor);
        }
    }

    /// `pdf:econtent`: restores the state and the previous TeX coordinate origin.
    pub(crate) fn end_content(&mut self) {
        if self.coords_overflow > 0 {
            self.coords_overflow -= 1;
        } else if self.coords.len() > 1 {
            self.coords.pop();
        } else if self.form.is_none() {
            // PGF leaves the content of its picture in a form that has none, and that is fine.
            self.warn("ignored pdf:econtent without a matching pdf:bcontent".to_owned());
            return;
        }
        self.write("Q");
        self.restore();
    }

    // ----- Colour stack ----------------------------------------------------------------------

    pub(crate) fn push_color(&mut self, color: Color) {
        if self.colors.len() >= MAX_STACK_DEPTH {
            self.colors_overflow += 1;
            self.warn(format!("color stack exceeds {MAX_STACK_DEPTH} levels"));
            return;
        }
        self.colors.push(color);
        self.apply_color(color);
    }

    pub(crate) fn pop_color(&mut self) {
        if self.colors_overflow > 0 {
            self.colors_overflow -= 1;
            return;
        }
        self.colors.pop();
        self.apply_color(self.colors.last().copied().unwrap_or(Color::BLACK));
    }

    /// Replaces the colour on top of the stack without pushing.
    pub(crate) fn set_color(&mut self, color: Color) {
        if let Some(top) = self.colors.last_mut() {
            *top = color;
        }
        self.apply_color(color);
    }

    fn apply_color(&mut self, color: Color) {
        if self.form.is_some() {
            let fill = color_operator(color, false);
            let stroke = color_operator(color, true);
            self.write(&format!("{fill} {stroke}"));
        }
        self.state.fill_pattern = None;
        self.state.fill = color;
        self.state.stroke = color;
    }

    // ----- Links -----------------------------------------------------------------------------

    /// Starts tracking the extent of everything typeset until [`Self::end_link`].
    pub(crate) fn begin_link(&mut self, target: LinkTarget, border: Option<LinkBorder>) {
        self.end_link();
        self.link = Some(ActiveLink {
            target,
            border,
            rects: Vec::new(),
        });
    }

    /// Emits one annotation per line of tracked link content.
    pub(crate) fn end_link(&mut self) {
        let Some(link) = self.link.take() else {
            return;
        };
        for rect in link.rects {
            self.push_link(rect, link.target.clone(), link.border.clone());
        }
    }

    /// Emits a link annotation for `rect`, given in page space.
    pub(crate) fn push_link(&mut self, rect: Rect, target: LinkTarget, border: Option<LinkBorder>) {
        if !self.has_space() {
            return;
        }
        let id = self.alloc_item_id();
        let kind = SceneKind::LinkAnnotation(LinkAnnotation {
            rect,
            target,
            border,
        });
        match SceneItem::new(id, rect, SpanId::DETACHED, None, kind) {
            Ok(item) => self.items.push(item),
            Err(err) => self.warn(format!("dropped an invalid link annotation: {err}")),
        }
    }

    /// Maps `rect` from the innermost open group to page space.
    pub(crate) fn to_page_space(&self, rect: Rect) -> Rect {
        self.groups
            .iter()
            .rev()
            .fold(rect, |acc, group| group.transform.transform_rect(acc))
    }

    fn track_link(&mut self, bbox: Rect) {
        if self.link.is_none() || (bbox.width <= 0.0 && bbox.height <= 0.0) {
            return;
        }
        let rect = self.to_page_space(bbox);
        let Some(link) = self.link.as_mut() else {
            return;
        };
        match link.rects.last_mut() {
            Some(last)
                if rect.min_y() < last.max_y() + LINK_LINE_GAP_PT
                    && last.min_y() < rect.max_y() + LINK_LINE_GAP_PT =>
            {
                *last = last.union(&rect);
            }
            _ => link.rects.push(rect),
        }
    }

    // ----- Forms and other PDF objects --------------------------------------------------------

    /// Whether `special` starts the first form of the page.
    pub(crate) fn needs_outlook(&self, special: &str) -> bool {
        let command = special.trim().strip_prefix("pdf:").map(split_command);
        self.outlook.is_none() && matches!(command, Some(("bxobj" | "beginxobj", _)))
    }

    /// Reads the dictionaries that `specials`, the rest of the page, define.
    pub(crate) fn set_outlook(&mut self, specials: &[Vec<u8>]) {
        let mut outlook = PdfObjects::default();
        for special in specials {
            let special = String::from_utf8_lossy(special);
            let command = special.trim().strip_prefix("pdf:").map(split_command);
            if let Some(("put", args)) = command
                && let Some((name, entries)) = outlook.put(args)
                && name != "resources"
            {
                outlook.define(&format!("@{name} <<{}>>", write_entries(&entries)));
            }
        }
        self.outlook = Some(outlook);
    }

    /// Handles `pdf:` specials about named objects, and returns `false` for others.
    pub(crate) fn run_object_special(
        &mut self,
        command: &str,
        args: &str,
        cursor: Point,
        pictures: &mut Pictures<'_>,
    ) -> Result<bool, SceneError> {
        match command {
            "obj" | "object" => self.objects.define(args),
            "stream" => self.objects.define_stream(args),
            "bxobj" | "beginxobj" => {
                if let Some((name, options)) = split_reference(args) {
                    let length = |key| dim_option(options, key).unwrap_or(0.0);
                    let corners = options.split_once("bbox").map(|(_, corners)| {
                        let corners = corners.split_ascii_whitespace();
                        corners.map_while(parse_number).collect::<Vec<f64>>()
                    });
                    let bounds = match corners.as_deref() {
                        Some(&[left, bottom, right, top, ..]) => FormBox {
                            left,
                            bottom,
                            right,
                            top,
                        },
                        _ => FormBox {
                            left: 0.0,
                            bottom: -length("depth"),
                            right: length("width"),
                            top: length("height"),
                        },
                    };
                    self.begin_form(name.to_owned(), bounds, cursor);
                }
            }
            "exobj" | "endxobj" => self.end_form(args),
            "uxobj" | "usexobj" => {
                if let Some((name, options)) = split_reference(args) {
                    self.use_form(name, options, cursor, pictures)?;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `pdf:put @name <<...>>`; returns the entries if they are for an object that the file has by
    /// itself, such as `@catalog`.
    pub(crate) fn put_object(&mut self, args: &str) -> Option<(String, Entries)> {
        let (name, entries) = self.objects.put(args)?;
        if name == "resources" {
            merge_entries(&mut self.pdf_resources, entries);
            return None;
        }
        Some((name, entries))
    }

    /// Reads a dictionary, given in place or by reference to an object.
    pub(crate) fn dictionary(&self, value: &str) -> Option<Entries> {
        self.objects.entries(value)
    }

    fn begin_form(&mut self, name: String, bounds: FormBox, cursor: Point) {
        let mut depth = 0;
        let mut form = self.form.as_ref();
        while let Some(open) = form {
            depth += 1;
            form = open.outer.form.as_ref();
        }
        if depth >= MAX_FORM_DEPTH {
            self.warn(format!("forms are nested more than {MAX_FORM_DEPTH} deep"));
            return;
        }
        let inner = Self {
            page_index: self.page_index,
            page_height: self.page_height,
            state: GraphicsState::new(Point::ZERO),
            coords: vec![cursor],
            colors: self.colors.last().copied().into_iter().collect(),
            next_item_seq: self.next_item_seq,
            objects: std::mem::take(&mut self.objects),
            outlook: self.outlook.take(),
            reported: std::mem::take(&mut self.reported),
            ..Self::new()
        };
        let outer = std::mem::replace(self, inner);
        self.form = Some(Box::new(OpenForm {
            name,
            bounds,
            content: String::new(),
            has_shading: false,
            outer,
        }));
        self.apply_color(self.colors.last().copied().unwrap_or(Color::BLACK));
    }

    fn end_form(&mut self, attributes: &str) {
        let Some(form) = self.form.take() else {
            return;
        };
        let form = *form;
        let items = self.close_all();
        let inner = std::mem::replace(self, form.outer);
        self.objects = inner.objects;
        self.outlook = inner.outlook;
        self.reported = inner.reported;
        self.next_item_seq = inner.next_item_seq;
        for warning in inner.warnings {
            self.warn(warning.message);
        }
        self.objects.define_form(
            form.name,
            Form {
                bounds: form.bounds,
                content: form.content,
                resources: inner.pdf_resources,
                attributes: parse_entries(attributes).unwrap_or_default(),
                items,
                has_shading: form.has_shading,
            },
        );
    }

    fn use_form(
        &mut self,
        name: &str,
        options: &str,
        cursor: Point,
        pictures: &mut Pictures<'_>,
    ) -> Result<(), SceneError> {
        let Some(form) = self.objects.form(name) else {
            self.warn(format!("ignored the unknown form @{name}"));
            return Ok(());
        };
        let shift = self.cursor_shift(cursor);
        let matrix = parse_transform_options(options);
        let position = matrix.map_or_else(String::new, |m| {
            let [a, b, c, d, e, f] = m.map(number);
            format!("{a} {b} {c} {d} {e} {f} cm ")
        });
        self.write_at(shift, &format!("q {position}/{name} Do Q"));
        if self.form.is_some() {
            let entry = (name.to_owned(), format!("@{name}"));
            self.add_form_resource("XObject", entry);
        }

        let at = self.place(cursor);
        let mut transform = Transform2D([1.0, 0.0, 0.0, 1.0, at.x, at.y]);
        if let Some(matrix) = matrix {
            transform = transform.multiply(&scene_matrix(matrix, Point::ZERO));
        }
        let group = find_entry(&form.attributes, "Group");
        let mut children = if form.has_shading {
            let picture = self
                .objects
                .picture(&form.content, &form.resources, form.bounds, group);
            let Some(item) = self.picture_item(picture, form.bounds, Point::ZERO, pictures)? else {
                return Ok(());
            };
            vec![item]
        } else {
            form.items.clone()
        };
        if children.is_empty() {
            return Ok(());
        }
        // Most forms contain nothing outside of their box, and need no clip.
        let FormBox {
            left,
            bottom,
            right,
            top,
        } = form.bounds;
        let is_outside = |area: Rect| {
            area.min_x() < left - BOX_TOLERANCE
                || area.max_x() > right + BOX_TOLERANCE
                || area.min_y() < -top - BOX_TOLERANCE
                || area.max_y() > -bottom + BOX_TOLERANCE
        };
        let has_box = right > left && top > bottom;
        let clip = (has_box && children.iter().any(|child| is_outside(child.bbox))).then(|| {
            vec![
                PathCmd::MoveTo(canon_point(left, -bottom)),
                PathCmd::LineTo(canon_point(right, -bottom)),
                PathCmd::LineTo(canon_point(right, -top)),
                PathCmd::LineTo(canon_point(left, -top)),
                PathCmd::Close,
            ]
        });
        let (opacity, compositing) = match group {
            Some(group) => (self.state.fill_opacity, self.layer_compositing(group)),
            None => {
                self.pass_on_state(&mut children);
                (1.0, Compositing::default())
            }
        };
        self.push_group(GroupItem {
            transform,
            clip,
            clip_rule: FillRule::NonZero,
            opacity,
            compositing,
            children,
        });
        Ok(())
    }

    /// Applies the current opacity and blend mode to each item of a form without `/Group`, unless
    /// the form sets its own.
    fn pass_on_state(&mut self, items: &mut [SceneItem]) {
        let blend_mode = self.state.blend_mode;
        for item in items {
            match &mut item.kind {
                SceneKind::LinkAnnotation(_) => continue,
                SceneKind::Group(group) if !group.is_layer() => {
                    self.pass_on_state(&mut group.children);
                    continue;
                }
                _ => {}
            }
            let opacity = if is_stroke(item) {
                self.state.stroke_opacity
            } else {
                self.state.fill_opacity
            };
            if opacity == 1.0 && blend_mode == BlendMode::Normal {
                continue;
            }
            if let SceneKind::Group(group) = &mut item.kind {
                if group.opacity == 1.0 {
                    group.opacity = opacity;
                }
                if group.compositing.blend_mode == BlendMode::Normal {
                    group.compositing.blend_mode = blend_mode;
                }
                continue;
            }
            let layer = GroupItem {
                transform: Transform2D::IDENTITY,
                clip: None,
                clip_rule: FillRule::NonZero,
                opacity,
                compositing: Compositing {
                    blend_mode,
                    ..Compositing::default()
                },
                children: vec![item.clone()],
            };
            let id = self.alloc_item_id();
            match SceneItem::group(id, SpanId::DETACHED, None, layer) {
                Ok(layer) => *item = layer,
                Err(err) => self.warn(format!("ignored the opacity of an item: {err}")),
            }
        }
    }

    /// Makes an image of `picture`, whose `bounds` are relative to `origin`.
    fn picture_item(
        &mut self,
        picture: Option<(Vec<u8>, Size)>,
        bounds: FormBox,
        origin: Point,
        pictures: &mut Pictures<'_>,
    ) -> Result<Option<SceneItem>, SceneError> {
        let size = picture.as_ref().map(|(_, size)| *size);
        let image = picture.and_then(|picture| pictures.add(picture));
        let (Some(image_id), Some(size)) = (image, size) else {
            self.warn("dropped a gradient or pattern".to_owned());
            return Ok(None);
        };
        let dest_rect = Rect::new(
            canon(origin.x + bounds.left),
            canon(origin.y - bounds.top),
            canon(size.width),
            canon(size.height),
        )?;
        let id = self.alloc_item_id();
        let kind = SceneKind::Image(ImageItem {
            image_id,
            dest_rect,
            transform: Transform2D::IDENTITY,
        });
        SceneItem::new(id, dest_rect, SpanId::DETACHED, None, kind).map(Some)
    }

    pub(crate) fn has_mask(&self) -> bool {
        self.state.mask.is_some()
    }

    /// Operators that set the current soft mask in a picture with the current coordinates, and the
    /// entry of the picture's resources for them.
    pub(crate) fn mask_operators(&self) -> Option<(String, (String, String))> {
        let mask = self.state.mask.as_ref()?;
        let name = &mask.name;
        let entry = self
            .objects
            .resource(&self.pdf_resources, "ExtGState", name)?;
        let since = self.groups.get(mask.open_groups..).unwrap_or_default();
        let inner = since.iter().fold(Transform2D::IDENTITY, |outer, group| {
            outer.multiply(&group.transform)
        });
        let origin = self.state.origin;
        let operators = format!(
            "{} cm /{name} gs {} cm\n",
            change_of_origin(inverse(inner)?, mask.origin, origin),
            change_of_origin(inner, origin, mask.origin)
        );
        Some((
            operators,
            ("ExtGState".to_owned(), format!("<</{name} {entry}>>")),
        ))
    }

    /// Fills `commands` with a pattern or through a soft mask, which only PDF can describe.
    fn paint_as_picture(
        &mut self,
        commands: &[PathCmd],
        rule: FillRule,
        pictures: &mut Pictures<'_>,
    ) -> Result<(), SceneError> {
        let origin = self.state.origin;
        let path = PathItem {
            commands: commands.to_vec(),
            fill: None,
            stroke: None,
        };
        let Some(area) = path.bounds()? else {
            return Ok(());
        };
        let bounds = FormBox {
            left: area.x - origin.x,
            bottom: origin.y - area.max_y(),
            right: area.max_x() - origin.x,
            top: origin.y - area.y,
        };
        let mut resources = self.pdf_resources.clone();
        // All masks of the document are in one table, of which the picture needs one entry.
        resources.retain(|(category, _)| category != "ExtGState");
        let mut content = String::new();
        if self.has_mask() {
            let Some((operators, entry)) = self.mask_operators() else {
                self.warn("dropped a path with an invalid soft mask".to_owned());
                return Ok(());
            };
            content = operators;
            resources.push(entry);
        }
        match &self.state.fill_pattern {
            Some(pattern) => content.push_str(pattern),
            None => content.push_str(&color_operator(self.state.fill, false)),
        }
        content.push_str(&path_operators(commands, origin));
        content.push_str(if rule == FillRule::EvenOdd { "f*" } else { "f" });
        let picture = self.objects.picture(&content, &resources, bounds, None);
        if let Some(item) = self.picture_item(picture, bounds, origin, pictures)? {
            self.push_with_opacity(area, item.kind, self.state.fill_opacity);
        }
        Ok(())
    }

    fn set_graphics_state(&mut self, name: &str) {
        let Some(value) = self.use_resource("ExtGState", name) else {
            self.warn(format!("ignored the unknown graphics state /{name}"));
            return;
        };
        let later = || self.outlook.as_ref()?.entries(&value);
        let Some(entries) = self.objects.entries(&value).or_else(later) else {
            // TeX may write the object on a later page.
            self.warn(format!(
                "ignored the graphics state /{name}, which is not defined yet"
            ));
            return;
        };
        let opacity = |key| {
            let value = parse_number(find_entry(&entries, key)?)?;
            Some(value.clamp(0.0, 1.0) as f32)
        };
        if let Some(opacity) = opacity("ca") {
            self.state.fill_opacity = opacity;
        }
        if let Some(opacity) = opacity("CA") {
            self.state.stroke_opacity = opacity;
        }
        if let Some(mask) = find_entry(&entries, "SMask") {
            self.state.mask = (mask != "/None").then(|| SoftMask {
                name: name.to_owned(),
                origin: self.state.origin,
                open_groups: self.groups.len(),
            });
        }
        if let Some(modes) = find_entry(&entries, "BM") {
            // The first known one of a list counts.
            let names = || {
                modes
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|name| !name.is_empty())
            };
            let known = names().find_map(|name| {
                let mut all = BlendMode::ALL.into_iter();
                // `Compatible` is an old name of `Normal`.
                all.find(|mode| mode.pdf_name() == name)
                    .or((name == "Compatible").then_some(BlendMode::Normal))
            });
            if known.is_none() {
                self.warn(format!("ignored the unknown blend mode {modes}"));
            }
            self.state.blend_mode = known.unwrap_or_default();
        }
    }

    /// Finds an entry of the current resources. Those of a page also hold for its forms, whose own
    /// ones then get the entry.
    fn use_resource(&mut self, category: &str, name: &str) -> Option<String> {
        let mut resources = Some(&self.pdf_resources);
        let mut form = self.form.as_ref();
        while let Some(own) = resources {
            let later = || self.outlook.as_ref()?.resource(own, category, name);
            let value = self.objects.resource(own, category, name);
            if let Some(value) = value.or_else(later) {
                if self.form.is_some() {
                    self.add_form_resource(category, (name.to_owned(), value.clone()));
                }
                return Some(value);
            }
            resources = form.map(|open| &open.outer.pdf_resources);
            form = form.and_then(|open| open.outer.form.as_ref());
        }
        None
    }

    /// Adds `entry` to a table of the open form's resources, unless the table is shared.
    fn add_form_resource(&mut self, category: &str, entry: (String, String)) {
        let table = find_entry(&self.pdf_resources, category).unwrap_or("<<>>");
        if let Some(mut entries) = parse_entries(table) {
            merge_entries(&mut entries, vec![entry]);
            let table = format!("<<{}>>", write_entries(&entries));
            merge_entries(&mut self.pdf_resources, vec![(category.to_owned(), table)]);
        }
    }

    /// Adds operators to the content of the open form.
    fn write(&mut self, operators: &str) {
        if let Some(form) = &mut self.form {
            form.content.push_str(operators);
            form.content.push('\n');
        }
    }

    /// Like [`Self::write`], for operators relative to a point `shift` away from the origin.
    fn write_at(&mut self, shift: Point, operators: &str) {
        if self.form.is_none() {
            return;
        }
        if shift == Point::ZERO {
            return self.write(operators);
        }
        let [x, y] = [shift.x, -shift.y];
        self.write(&format!(
            "1 0 0 1 {} {} cm {operators} 1 0 0 1 {} {} cm",
            number(x),
            number(y),
            number(-x),
            number(-y)
        ));
    }

    // ----- Literals --------------------------------------------------------------------------

    /// Interprets PDF operators. With `cursor` set, coordinates are relative to that TeX position;
    /// otherwise they are in the current user space (page or `pdf:bcontent` origin).
    pub(crate) fn run_literal(
        &mut self,
        source: &str,
        cursor: Option<Point>,
        pictures: &mut Pictures<'_>,
    ) -> Result<(), SceneError> {
        let shift = cursor.map_or(Point::ZERO, |c| self.cursor_shift(c));
        self.write_at(shift, source);
        let mut operands: Vec<Operand> = Vec::new();
        let mut in_text = false;
        for token in tokenize(source) {
            match token {
                Token::Operand(operand) => operands.push(operand),
                Token::Operator(op) => {
                    if in_text {
                        in_text = op != "ET";
                    } else if op == "BT" {
                        in_text = true;
                        self.warn("ignored a PDF text object in a literal special".to_owned());
                    } else if op == "BI" {
                        self.warn("ignored an inline image in a literal special".to_owned());
                        return Ok(());
                    } else {
                        self.execute(op, &operands, shift, pictures)?;
                    }
                    operands.clear();
                }
            }
        }
        Ok(())
    }

    /// Runs one operator; `shift` is where its coordinates start from the current origin.
    pub(crate) fn execute(
        &mut self,
        op: &str,
        operands: &[Operand],
        shift: Point,
        pictures: &mut Pictures<'_>,
    ) -> Result<(), SceneError> {
        let expected = match op {
            "q" | "Q" | "h" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n"
            | "W" | "W*" => 0,
            "w" | "J" | "j" | "M" | "g" | "G" => 1,
            "m" | "l" => 2,
            "rg" | "RG" => 3,
            "v" | "y" | "re" | "k" | "K" => 4,
            "c" | "cm" => 6,
            "d" => {
                self.set_dash(operands);
                return Ok(());
            }
            "gs" => {
                if let [.., Operand::Name(name)] = operands {
                    self.set_graphics_state(name);
                }
                return Ok(());
            }
            "sh" => {
                match &mut self.form {
                    Some(form) => form.has_shading = true,
                    None => self.warn("ignored a gradient outside of a form".to_owned()),
                }
                return Ok(());
            }
            "cs" | "CS" | "sc" | "SC" | "scn" | "SCN" => {
                self.set_color_components(op, operands);
                return Ok(());
            }
            // Marked content and rendering hints carry nothing to draw.
            "BMC" | "BDC" | "EMC" | "MP" | "DP" | "ri" | "i" | "BX" | "EX" => return Ok(()),
            _ => {
                self.warn(format!("ignored unsupported PDF operator `{op}`"));
                return Ok(());
            }
        };
        let mut n = [0.0f64; 6];
        let start = operands.len().checked_sub(expected);
        let args = start.and_then(|s| operands.get(s..)).unwrap_or(&[]);
        let numeric = args.iter().zip(&mut n).all(|(operand, slot)| {
            if let Operand::Number(value) = operand {
                *slot = *value;
                true
            } else {
                false
            }
        });
        if start.is_none() || !numeric || !in_range(&n) {
            self.warn(format!("ignored PDF operator `{op}` with invalid operands"));
            return Ok(());
        }
        if matches!(op, "g" | "rg" | "k") {
            self.state.fill_pattern = None;
        }

        let at = |x: f64, y: f64, origin: Point| {
            canon_point(origin.x + shift.x + x, origin.y + shift.y - y)
        };
        let origin = self.state.origin;
        match op {
            "q" => self.save(),
            "Q" => self.restore(),
            "cm" => self.concat(n, shift),
            "m" => self.move_to(at(n[0], n[1], origin)),
            "l" => {
                let to = at(n[0], n[1], origin);
                self.segment(op, to, |_| PathCmd::LineTo(to));
            }
            "c" => {
                let ctrl1 = at(n[0], n[1], origin);
                let ctrl2 = at(n[2], n[3], origin);
                let to = at(n[4], n[5], origin);
                self.segment(op, to, |_| PathCmd::CubicTo { ctrl1, ctrl2, to });
            }
            "v" => {
                let ctrl2 = at(n[0], n[1], origin);
                let to = at(n[2], n[3], origin);
                self.segment(op, to, |from| PathCmd::CubicTo {
                    ctrl1: from,
                    ctrl2,
                    to,
                });
            }
            "y" => {
                let ctrl1 = at(n[0], n[1], origin);
                let to = at(n[2], n[3], origin);
                self.segment(op, to, |_| PathCmd::CubicTo {
                    ctrl1,
                    ctrl2: to,
                    to,
                });
            }
            "re" => {
                let [x, y, w, h] = [n[0], n[1], n[2], n[3]];
                self.move_to(at(x, y, origin));
                self.path.extend([
                    PathCmd::LineTo(at(x + w, y, origin)),
                    PathCmd::LineTo(at(x + w, y + h, origin)),
                    PathCmd::LineTo(at(x, y + h, origin)),
                ]);
                self.close_path();
            }
            "h" => self.close_path(),
            "w" => self.state.line_width = canon(n[0].max(0.0)),
            "J" => {
                self.state.line_cap = match n[0] as i64 {
                    1 => LineCap::Round,
                    2 => LineCap::Square,
                    _ => LineCap::Butt,
                };
            }
            "j" => {
                self.state.line_join = match n[0] as i64 {
                    1 => LineJoin::Round,
                    2 => LineJoin::Bevel,
                    _ => LineJoin::Miter,
                };
            }
            "M" => self.state.miter_limit = canon(n[0].max(1.0)),
            "g" => self.state.fill = gray(n[0]),
            "G" => self.state.stroke = gray(n[0]),
            "rg" => self.state.fill = rgb_floats_to_color(n[0], n[1], n[2]),
            "RG" => self.state.stroke = rgb_floats_to_color(n[0], n[1], n[2]),
            "k" => self.state.fill = cmyk(n[0], n[1], n[2], n[3]),
            "K" => self.state.stroke = cmyk(n[0], n[1], n[2], n[3]),
            "W" => self.pending_clip = Some(FillRule::NonZero),
            "W*" => self.pending_clip = Some(FillRule::EvenOdd),
            _ => self.paint(op, pictures)?,
        }
        Ok(())
    }

    /// Handles colours of a colour space other than those with their own operators.
    fn set_color_components(&mut self, op: &str, operands: &[Operand]) {
        let is_stroke = op.starts_with(|c: char| c.is_ascii_uppercase());
        let numbers: Vec<f64> = operands
            .iter()
            .filter_map(|operand| match operand {
                Operand::Number(value) => Some(*value),
                _ => None,
            })
            .collect();
        match operands.last() {
            // A new space starts with black.
            Some(Operand::Name(space)) if op.eq_ignore_ascii_case("cs") => {
                if is_stroke {
                    self.state.stroke = Color::BLACK;
                } else {
                    self.use_resource("ColorSpace", space);
                    self.state.fill = Color::BLACK;
                    self.state.fill_pattern = Some(format!("/{space} cs "));
                }
            }
            Some(Operand::Name(pattern)) => {
                if is_stroke {
                    self.warn("ignored a pattern for strokes".to_owned());
                    return;
                }
                self.use_resource("Pattern", pattern);
                let mut operators = self.state.fill_pattern.take().unwrap_or_default();
                // Later colours in the same space replace earlier ones.
                operators.truncate(operators.find("cs ").map_or(0, |at| at + 3));
                for value in numbers {
                    operators.push_str(&number(value));
                    operators.push(' ');
                }
                operators.push_str(&format!("/{pattern} scn "));
                self.state.fill_pattern = Some(operators);
            }
            _ => {
                let color = match *numbers {
                    [level] => gray(level),
                    [r, g, b] => rgb_floats_to_color(r, g, b),
                    [c, m, y, k] => cmyk(c, m, y, k),
                    _ => return,
                };
                if is_stroke {
                    self.state.stroke = color;
                } else {
                    self.state.fill = color;
                    self.state.fill_pattern = None;
                }
            }
        }
    }

    fn set_dash(&mut self, operands: &[Operand]) {
        let [.., Operand::Array(dashes), Operand::Number(phase)] = operands else {
            self.warn("ignored PDF operator `d` with invalid operands".to_owned());
            return;
        };
        if !in_range(dashes) || !in_range(&[*phase]) || dashes.iter().any(|d| *d < 0.0) {
            self.warn("ignored PDF operator `d` with invalid operands".to_owned());
            return;
        }
        let total: f64 = dashes.iter().sum();
        if total <= 0.0 {
            // An empty or all-zero pattern means a solid line.
            self.state.dash_array.clear();
            self.state.dash_phase = 0.0;
            return;
        }
        self.state.dash_array = dashes.iter().copied().map(canon).collect();
        self.state.dash_phase = canon(if *phase < 0.0 {
            phase.rem_euclid(2.0 * total)
        } else {
            *phase
        });
    }

    fn move_to(&mut self, to: Point) {
        // Consecutive moves collapse into the last one, as in PDF.
        if matches!(self.path.last(), Some(PathCmd::MoveTo(_))) {
            self.path.pop();
        }
        self.path.push(PathCmd::MoveTo(to));
        self.subpath_start = Some(to);
        self.current_point = Some(to);
    }

    fn segment(&mut self, op: &str, to: Point, build: impl FnOnce(Point) -> PathCmd) {
        let Some(from) = self.current_point else {
            self.warn(format!(
                "ignored PDF operator `{op}` without a current point"
            ));
            return;
        };
        if matches!(self.path.last(), Some(PathCmd::Close)) {
            // Drawing on after `h` starts a new subpath at the closed one's start.
            self.path.push(PathCmd::MoveTo(from));
        }
        self.path.push(build(from));
        self.current_point = Some(to);
    }

    fn close_path(&mut self) {
        if matches!(self.path.last(), None | Some(PathCmd::Close)) {
            return;
        }
        self.path.push(PathCmd::Close);
        self.current_point = self.subpath_start;
    }

    fn paint(&mut self, op: &str, pictures: &mut Pictures<'_>) -> Result<(), SceneError> {
        if matches!(op, "s" | "b" | "b*") {
            self.close_path();
        }
        let mut commands = std::mem::take(&mut self.path);
        self.subpath_start = None;
        self.current_point = None;
        if matches!(commands.last(), Some(PathCmd::MoveTo(_))) {
            commands.pop();
        }
        let clip = self.pending_clip.take();
        if commands.is_empty() {
            return Ok(());
        }

        let mut fill = match op {
            "f" | "F" | "B" | "b" => Some(FillRule::NonZero),
            "f*" | "B*" | "b*" => Some(FillRule::EvenOdd),
            _ => None,
        }
        .map(|rule| FillStyle {
            color: self.state.fill,
            rule,
        });
        let stroke = matches!(op, "S" | "s" | "B" | "B*" | "b" | "b*").then(|| StrokeStyle {
            color: self.state.stroke,
            width: self.state.line_width,
            line_cap: self.state.line_cap,
            line_join: self.state.line_join,
            miter_limit: self.state.miter_limit,
            dash_array: self.state.dash_array.clone(),
            dash_phase: self.state.dash_phase,
        });
        let state = &self.state;
        if let Some(style) = &fill
            && (state.fill_pattern.is_some() || state.mask.is_some())
        {
            self.paint_as_picture(&commands, style.rule, pictures)?;
            fill = None;
        }
        // One opacity covers a path that is filled and stroked alike.
        let [fill_opacity, stroke_opacity] = [self.state.fill_opacity, self.state.stroke_opacity];
        let mut parts = vec![(fill, stroke, fill_opacity)];
        if stroke_opacity != fill_opacity {
            parts = parts
                .into_iter()
                .flat_map(|(fill, stroke, _)| {
                    [(fill, None, fill_opacity), (None, stroke, stroke_opacity)]
                })
                .collect();
        }
        for (fill, stroke, opacity) in parts {
            if fill.is_none() && stroke.is_none() {
                continue;
            }
            let path = PathItem {
                commands: commands.clone(),
                fill,
                stroke,
            };
            let bbox = path.bounds().ok().flatten().and_then(|bounds| {
                let margin = path
                    .stroke
                    .as_ref()
                    .map_or(0.0, |s| stroke_margin(s, &path.commands));
                bounds.inflate(margin).ok()
            });
            match bbox {
                Some(bbox) => self.push_with_opacity(bbox, SceneKind::Path(path), opacity),
                None => self.warn("dropped a path with invalid geometry".to_owned()),
            }
        }

        if let Some(rule) = clip {
            if let Some(group) = self.reusable_group() {
                group.clip = Some((commands, rule));
            } else {
                self.open_group(Transform2D::IDENTITY, Some((commands, rule)));
            }
        }
        Ok(())
    }
}

/// Whether `item`, or the only item of the layer `item`, is a path that is only stroked.
fn is_stroke(item: &SceneItem) -> bool {
    match &item.kind {
        SceneKind::Path(path) => path.fill.is_none(),
        SceneKind::Group(group) => {
            matches!(group.children.as_slice(), [child] if matches!(&child.kind, SceneKind::Path(path) if path.fill.is_none()))
        }
        _ => false,
    }
}

fn inverse(transform: Transform2D) -> Option<Transform2D> {
    let [a, b, c, d, e, f] = transform.as_array();
    let determinant = a * d - b * c;
    let inverse = [
        d / determinant,
        -b / determinant,
        -c / determinant,
        a / determinant,
        (c * f - d * e) / determinant,
        (b * e - a * f) / determinant,
    ];
    in_range(&inverse).then_some(Transform2D(inverse))
}

/// Writes the scene transform as a PDF matrix from coordinates relative to `from` to coordinates
/// relative to `to`.
fn change_of_origin(transform: Transform2D, from: Point, to: Point) -> String {
    let [a, b, c, d, ..] = transform.as_array();
    let origin = transform.transform_point(from);
    [a, -b, -c, d, origin.x - to.x, to.y - origin.y]
        .map(number)
        .join(" ")
}

/// Writes `color` as an operator for fills or strokes.
pub(crate) fn color_operator(color: Color, is_stroke: bool) -> String {
    let (operands, operator) = match color {
        Color::Gray(level) => (vec![level], "g"),
        Color::Cmyk { c, m, y, k } => (vec![c, m, y, k], "k"),
        Color::Rgba8 { r, g, b, .. } => ([r, g, b].map(|v| f32::from(v) / 255.0).to_vec(), "rg"),
    };
    let mut text = String::new();
    for operand in operands {
        text.push_str(&number(f64::from(operand)));
        text.push(' ');
    }
    text.push_str(&if is_stroke {
        operator.to_ascii_uppercase()
    } else {
        operator.to_owned()
    });
    text.push(' ');
    text
}

/// Writes a path relative to `origin`.
fn path_operators(commands: &[PathCmd], origin: Point) -> String {
    let mut text = String::new();
    let mut write = |points: &[Point], operator: &str| {
        for point in points {
            text.push_str(&number(point.x - origin.x));
            text.push(' ');
            text.push_str(&number(origin.y - point.y));
            text.push(' ');
        }
        text.push_str(operator);
        text.push('\n');
    };
    for command in commands {
        match *command {
            PathCmd::MoveTo(to) => write(&[to], "m"),
            PathCmd::LineTo(to) => write(&[to], "l"),
            PathCmd::CubicTo { ctrl1, ctrl2, to } => write(&[ctrl1, ctrl2, to], "c"),
            PathCmd::Close => write(&[], "h"),
        }
    }
    text
}

/// Converts the Y-up PDF matrix `m`, given relative to `pivot`, into a scene-space transform.
pub(crate) fn scene_matrix(m: [f64; 6], pivot: Point) -> Transform2D {
    let [a, b, c, d, e, f] = m;
    Transform2D([
        canon(a),
        canon(-b),
        canon(-c),
        canon(d),
        canon(pivot.x + e - (a * pivot.x - c * pivot.y)),
        canon(pivot.y - f - (d * pivot.y - b * pivot.x)),
    ])
}

/// Largest distance the stroke outline can extend beyond the path geometry.
fn stroke_margin(stroke: &StrokeStyle, commands: &[PathCmd]) -> f64 {
    let has_corner = commands.len() > 2;
    let factor = if has_corner && stroke.line_join == LineJoin::Miter {
        stroke.miter_limit.max(std::f64::consts::SQRT_2)
    } else {
        std::f64::consts::SQRT_2
    };
    stroke.width * 0.5 * factor
}

fn gray(level: f64) -> Color {
    Color::Gray(level.clamp(0.0, 1.0) as f32)
}

fn cmyk(c: f64, m: f64, y: f64, k: f64) -> Color {
    let unit = |v: f64| v.clamp(0.0, 1.0) as f32;
    Color::Cmyk {
        c: unit(c),
        m: unit(m),
        y: unit(y),
        k: unit(k),
    }
}
