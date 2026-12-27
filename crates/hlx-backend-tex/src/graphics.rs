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

use hlx_scene::{
    Color, FillRule, FillStyle, GroupItem, ItemId, LineCap, LineJoin, LinkAnnotation, LinkTarget,
    MAX_GROUP_DEPTH, PathCmd, PathItem, Point, Rect, SceneItem, SceneKind, Size, SpanId,
    StrokeStyle, Transform2D,
};

use crate::pdf_literal::{Operand, Token, tokenize};
use crate::specials::rgb_floats_to_color;

/// Maximum depth of the graphics-state, colour and coordinate stacks.
pub(crate) const MAX_STACK_DEPTH: usize = 128;

/// Largest coordinate or matrix entry accepted before geometry is dropped as malformed.
const MAX_MAGNITUDE: f64 = 1e9;

/// Decimal grid (`1e-6 pt`) that lowered literal geometry is snapped to.
const CANON_SCALE: f64 = 1e6;

/// Vertical gap (pt) below which consecutive link content counts as the same line.
const LINK_LINE_GAP_PT: f64 = 1.0;

/// Non-fatal problem found while lowering XDV specials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdvWarning {
    /// 0-based page the special appeared on.
    pub page_index: u32,
    /// Human-readable description.
    pub message: String,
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
    /// Scene position of the literal user-space origin inside the innermost open group.
    origin: Point,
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
    children: Vec<SceneItem>,
}

#[derive(Debug, Clone)]
struct ActiveLink {
    target: LinkTarget,
    rects: Vec<Rect>,
}

/// Graphics interpreter for the page currently being translated.
#[derive(Debug, Clone)]
pub(crate) struct PageGraphics {
    page_index: u32,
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
    path: Vec<PathCmd>,
    subpath_start: Option<Point>,
    current_point: Option<Point>,
    pending_clip: Option<FillRule>,
    link: Option<ActiveLink>,
    next_item_seq: u64,
    warnings: Vec<XdvWarning>,
}

impl PageGraphics {
    pub(crate) fn new() -> Self {
        let origin = Point::ZERO;
        Self {
            page_index: 0,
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
            path: Vec::new(),
            subpath_start: None,
            current_point: None,
            pending_clip: None,
            link: None,
            next_item_seq: 1,
            warnings: Vec::new(),
        }
    }

    /// Starts a fresh page, keeping only the colour stack, warnings and item numbering.
    pub(crate) fn begin_page(&mut self, page_index: u32, size: Size) {
        let next_item_seq = self.next_item_seq;
        let warnings = std::mem::take(&mut self.warnings);
        let colors = std::mem::take(&mut self.colors);
        let origin = Point {
            x: 0.0,
            y: size.height,
        };
        *self = Self {
            page_index,
            page_height: size.height,
            state: GraphicsState::new(origin),
            colors,
            coords: vec![origin],
            next_item_seq,
            warnings,
            ..Self::new()
        };
        self.apply_color(self.colors.last().copied().unwrap_or(Color::BLACK));
    }

    /// Re-anchors the bottom-left page origin after a mid-page `pdf:pagesize`.
    pub(crate) fn set_page_size(&mut self, size: Size) {
        let dy = size.height - self.page_height;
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
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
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

    /// Appends `kind` to the innermost open group, dropping (with a warning) invalid geometry.
    pub(crate) fn push(&mut self, bbox: Rect, kind: SceneKind) {
        if !in_range(&[bbox.x, bbox.y, bbox.width, bbox.height]) {
            self.warn("dropped an item with out-of-range geometry".to_owned());
            return;
        }
        let id = self.alloc_item_id();
        match SceneItem::new(id, bbox, SpanId::DETACHED, None, kind) {
            Ok(item) => {
                self.track_link(bbox);
                self.push_item(item);
            }
            Err(err) => self.warn(format!("dropped an invalid item: {err}")),
        }
    }

    fn push_item(&mut self, item: SceneItem) {
        match self.groups.last_mut() {
            Some(group) => group.children.push(item),
            None => self.items.push(item),
        }
    }

    /// Number of groups that belong to enclosing saved states and must not be modified.
    fn group_floor(&self) -> usize {
        self.saved.last().map_or(0, |saved| saved.open_groups)
    }

    /// Returns the innermost group if it is still empty, unclipped and owned by this state level.
    fn reusable_group(&mut self) -> Option<&mut OpenGroup> {
        if self.groups.len() <= self.group_floor() {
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
            children: Vec::new(),
        });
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
        let id = self.alloc_item_id();
        let item = SceneItem::group(
            id,
            SpanId::DETACHED,
            None,
            GroupItem {
                transform: group.transform,
                clip,
                clip_rule,
                opacity: 1.0,
                children: group.children,
            },
        );
        match item {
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
        self.concat(m, shift);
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
        } else {
            self.warn("ignored pdf:econtent without a matching pdf:bcontent".to_owned());
            return;
        }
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
        self.state.fill = color;
        self.state.stroke = color;
    }

    // ----- Links -----------------------------------------------------------------------------

    /// Starts tracking the extent of everything typeset until [`Self::end_link`].
    pub(crate) fn begin_link(&mut self, target: LinkTarget) {
        self.end_link();
        self.link = Some(ActiveLink {
            target,
            rects: Vec::new(),
        });
    }

    /// Emits one annotation per line of tracked link content.
    pub(crate) fn end_link(&mut self) {
        let Some(link) = self.link.take() else {
            return;
        };
        for rect in link.rects {
            self.push_link(rect, link.target.clone());
        }
    }

    /// Emits a link annotation for `rect`, given in page space.
    pub(crate) fn push_link(&mut self, rect: Rect, target: LinkTarget) {
        let id = self.alloc_item_id();
        let kind = SceneKind::LinkAnnotation(LinkAnnotation { rect, target });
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

    // ----- Literals --------------------------------------------------------------------------

    /// Interprets PDF operators. With `cursor` set, coordinates are relative to that TeX position;
    /// otherwise they are in the current user space (page or `pdf:bcontent` origin).
    pub(crate) fn run_literal(&mut self, source: &str, cursor: Option<Point>) {
        let shift = cursor.map_or(Point::ZERO, |c| self.cursor_shift(c));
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
                        return;
                    } else {
                        self.execute(op, &operands, shift);
                    }
                    operands.clear();
                }
            }
        }
    }

    fn execute(&mut self, op: &str, operands: &[Operand], shift: Point) {
        let expected = match op {
            "q" | "Q" | "h" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n"
            | "W" | "W*" => 0,
            "w" | "J" | "j" | "M" | "g" | "G" => 1,
            "m" | "l" => 2,
            "rg" | "RG" => 3,
            "v" | "y" | "re" | "k" | "K" => 4,
            "c" | "cm" => 6,
            "d" => return self.set_dash(operands),
            // Marked content and rendering hints carry nothing to draw.
            "BMC" | "BDC" | "EMC" | "MP" | "DP" | "ri" | "i" | "BX" | "EX" => return,
            _ => {
                self.warn(format!("ignored unsupported PDF operator `{op}`"));
                return;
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
            return;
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
            _ => self.paint(op),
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

    fn paint(&mut self, op: &str) {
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
            return;
        }

        let fill = match op {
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
        if fill.is_some() || stroke.is_some() {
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
                Some(bbox) => self.push(bbox, SceneKind::Path(path)),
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
    }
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
