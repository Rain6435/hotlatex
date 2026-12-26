use hlx_scene::{
    Color, FontId, GlyphRun, ItemId, PathCmd, PathItem, Point, Rect, SceneItem, SceneKind,
    StrokeStyle, StructTag,
};
use hlx_span::SpanId;

use crate::font::shape_text_run;

/// Parsed AST node for core inline and display LaTeX math.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MathNode {
    /// Sequence of adjacent math atoms.
    Seq(Vec<MathNode>),
    /// Plain symbol or variable text.
    Text(String),
    /// Operator symbol with surrounding math spacing.
    Op(String),
    /// Large operator (`\sum`, `\int`, `\prod`) optionally carrying limits.
    BigOp {
        symbol: String,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// Superscript / subscript attachment.
    Script {
        base: Box<MathNode>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// `\frac{num}{den}`.
    Frac {
        num: Box<MathNode>,
        den: Box<MathNode>,
    },
    /// `\sqrt[index]{radicand}`.
    Sqrt {
        index: Option<Box<MathNode>>,
        radicand: Box<MathNode>,
    },
    /// Row inside `align` / `aligned` separated by `\\` and `&`.
    AlignRows(Vec<Vec<MathNode>>),
}

/// Laid-out relative math box whose origin `(0, 0)` sits at its **baseline left**.
#[derive(Debug, Clone)]
pub(crate) struct LaidOutMath {
    pub(crate) items: Vec<SceneItem>,
    pub(crate) width: f64,
    /// Height above the baseline (positive).
    pub(crate) ascent: f64,
    /// Depth below the baseline (positive).
    pub(crate) descent: f64,
}

impl LaidOutMath {
    pub(crate) fn total_height(&self) -> f64 {
        self.ascent + self.descent
    }
}

/// Translates common LaTeX math command names (without leading `\`) to Unicode glyphs.
pub(crate) fn math_symbol_unicode(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        // Lowercase Greek
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ε",
        "varepsilon" => "ϵ",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "φ",
        "varphi" => "ϕ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        // Uppercase Greek
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // Operators & relations
        "infty" => "∞",
        "pm" => "±",
        "times" => "×",
        "div" => "÷",
        "cdot" => "⋅",
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "neq" | "ne" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "propto" => "∝",
        "partial" => "∂",
        "nabla" => "∇",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔",
        "ldots" | "cdots" | "dots" => "…",
        "prime" => "′",
        "top" => "⊤",
        "bot" => "⊥",
        "quad" => "  ",
        "qquad" => "    ",
        "," | ";" | ":" => " ",
        "!" => "",
        "{" => "{",
        "}" => "}",
        "%" => "%",
        "_" => "_",
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "log" => "log",
        "ln" => "ln",
        "exp" => "exp",
        "lim" => "lim",
        "max" => "max",
        "min" => "min",
        "det" => "det",
        "dim" => "dim",
        "sup" => "sup",
        "inf" => "inf",
        _ => return None,
    })
}

fn is_big_op(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "sum" => "∑",
        "int" => "∫",
        "prod" => "∏",
        _ => return None,
    })
}

fn is_relation_or_binop(s: &str) -> bool {
    matches!(
        s,
        "=" | "+"
            | "-"
            | "−"
            | "<"
            | ">"
            | "≤"
            | "≥"
            | "≠"
            | "≈"
            | "≡"
            | "∼"
            | "±"
            | "×"
            | "÷"
            | "⋅"
            | "∈"
            | "∉"
            | "⊂"
            | "⊆"
            | "⊃"
            | "⊇"
            | "∪"
            | "∩"
            | "→"
            | "←"
            | "⇒"
            | "⇐"
            | "⇔"
    )
}

/// Parses a LaTeX math expression string into a [`MathNode`] AST without panicking.
pub(crate) fn parse_math(latex: &str) -> MathNode {
    if latex.contains("\\\\") {
        let mut rows = Vec::new();
        for row_src in latex.split("\\\\") {
            let trimmed = row_src.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cells: Vec<MathNode> = trimmed
                .split('&')
                .map(|cell| {
                    let mut p = MathParser::new(cell.trim());
                    p.parse_seq(None)
                })
                .collect();
            rows.push(cells);
        }
        if !rows.is_empty() {
            return MathNode::AlignRows(rows);
        }
    }

    let mut parser = MathParser::new(latex);
    parser.parse_seq(None)
}

struct MathParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> MathParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.src.get(self.pos..)?.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn read_command_name(&mut self) -> &'a str {
        let start = self.pos;
        if let Some(ch) = self.peek() {
            if ch.is_ascii_alphabetic() {
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphabetic() {
                        self.pos += c.len_utf8();
                    } else {
                        break;
                    }
                }
            } else {
                self.pos += ch.len_utf8();
            }
        }
        self.src.get(start..self.pos).unwrap_or("")
    }

    fn parse_group_or_atom(&mut self) -> MathNode {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.bump();
                self.parse_seq(Some('}'))
            }
            _ => self
                .parse_single_atom()
                .unwrap_or_else(|| MathNode::Text(String::new())),
        }
    }

    fn parse_bracket_opt(&mut self) -> Option<MathNode> {
        self.skip_ws();
        if self.peek() == Some('[') {
            self.bump();
            Some(self.parse_seq(Some(']')))
        } else {
            None
        }
    }

    fn parse_seq(&mut self, stop: Option<char>) -> MathNode {
        let mut nodes = Vec::new();
        while self.pos < self.src.len() {
            self.skip_ws();
            let Some(ch) = self.peek() else {
                break;
            };
            if stop == Some(ch) {
                self.bump();
                break;
            }
            if ch == '}' && stop.is_none() {
                self.bump();
                break;
            }

            let Some(mut atom) = self.parse_single_atom() else {
                break;
            };

            // Collect optional subscripts and superscripts attached to `atom`.
            let mut sub: Option<MathNode> = None;
            let mut sup: Option<MathNode> = None;
            loop {
                self.skip_ws();
                match self.peek() {
                    Some('_') => {
                        self.bump();
                        sub = Some(self.parse_group_or_atom());
                    }
                    Some('^') => {
                        self.bump();
                        sup = Some(self.parse_group_or_atom());
                    }
                    _ => break,
                }
            }

            if sub.is_some() || sup.is_some() {
                atom = match atom {
                    MathNode::BigOp {
                        symbol,
                        sub: existing_sub,
                        sup: existing_sup,
                    } => MathNode::BigOp {
                        symbol,
                        sub: sub.or(existing_sub.map(|b| *b)).map(Box::new),
                        sup: sup.or(existing_sup.map(|b| *b)).map(Box::new),
                    },
                    other => MathNode::Script {
                        base: Box::new(other),
                        sub: sub.map(Box::new),
                        sup: sup.map(Box::new),
                    },
                };
            }

            nodes.push(atom);
        }

        if nodes.len() == 1 {
            nodes.pop().unwrap_or_else(|| MathNode::Text(String::new()))
        } else {
            MathNode::Seq(nodes)
        }
    }

    fn parse_single_atom(&mut self) -> Option<MathNode> {
        self.skip_ws();
        let ch = self.peek()?;
        match ch {
            '{' => {
                self.bump();
                Some(self.parse_seq(Some('}')))
            }
            '\\' => {
                self.bump();
                let cmd = self.read_command_name();
                match cmd {
                    "frac" | "dfrac" | "tfrac" => {
                        let num = self.parse_group_or_atom();
                        let den = self.parse_group_or_atom();
                        Some(MathNode::Frac {
                            num: Box::new(num),
                            den: Box::new(den),
                        })
                    }
                    "sqrt" => {
                        let index = self.parse_bracket_opt().map(Box::new);
                        let radicand = self.parse_group_or_atom();
                        Some(MathNode::Sqrt {
                            index,
                            radicand: Box::new(radicand),
                        })
                    }
                    "text" | "textrm" | "mathrm" | "mathbf" | "mathit" | "operatorname" => {
                        let content = self.parse_group_or_atom();
                        Some(content)
                    }
                    "label" => {
                        // Consume label argument without rendering it inside the formula.
                        let _ = self.parse_group_or_atom();
                        Some(MathNode::Text(String::new()))
                    }
                    "left" | "right" | "bigl" | "bigr" | "Bigl" | "Bigr" | "notag" | "nonumber" => {
                        // Skip delimiter sizing command; keep the delimiter glyph itself.
                        self.skip_ws();
                        if self.peek() == Some('.') {
                            self.bump();
                            Some(MathNode::Text(String::new()))
                        } else {
                            self.parse_single_atom()
                        }
                    }
                    other => {
                        if let Some(sym) = is_big_op(other) {
                            return Some(MathNode::BigOp {
                                symbol: sym.to_owned(),
                                sub: None,
                                sup: None,
                            });
                        }
                        if let Some(uni) = math_symbol_unicode(other) {
                            if is_relation_or_binop(uni) {
                                return Some(MathNode::Op(uni.to_owned()));
                            }
                            return Some(MathNode::Text(uni.to_owned()));
                        }
                        // Fallback: render unrecognized math command verbatim as text.
                        Some(MathNode::Text(other.to_owned()))
                    }
                }
            }
            '-' => {
                self.bump();
                Some(MathNode::Op("−".to_owned()))
            }
            '+' | '=' | '<' | '>' => {
                self.bump();
                Some(MathNode::Op(ch.to_string()))
            }
            '_' | '^' => {
                // Stray script operator without base.
                self.bump();
                let target = self.parse_group_or_atom();
                Some(MathNode::Script {
                    base: Box::new(MathNode::Text(String::new())),
                    sub: if ch == '_' {
                        Some(Box::new(target.clone()))
                    } else {
                        None
                    },
                    sup: if ch == '^' {
                        Some(Box::new(target))
                    } else {
                        None
                    },
                })
            }
            _ => {
                self.bump();
                let mut s = String::new();
                s.push(ch);
                // Group contiguous ASCII digits into one run.
                if ch.is_ascii_digit() {
                    while let Some(next) = self.peek() {
                        if next.is_ascii_digit() || next == '.' {
                            s.push(next);
                            self.pos += next.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                Some(MathNode::Text(s))
            }
        }
    }
}

/// Lays out a parsed [`MathNode`] relative to baseline `(0, 0)`, tagging every emitted
/// [`SceneItem`] with `StructTag::Formula { alt_latex }` and `span_id`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_math_node(
    node: &MathNode,
    font_id: FontId,
    font_bytes: &[u8],
    font_size_pt: f32,
    color: Color,
    span_id: SpanId,
    alt_latex: &str,
    display_mode: bool,
    occ: &mut u32,
) -> LaidOutMath {
    let mut ctx = MathLayoutCtx {
        font_id,
        font_bytes,
        color,
        span_id,
        alt_latex,
        occ,
    };
    ctx.layout(node, font_size_pt, display_mode)
}

struct MathLayoutCtx<'a> {
    font_id: FontId,
    font_bytes: &'a [u8],
    color: Color,
    span_id: SpanId,
    alt_latex: &'a str,
    occ: &'a mut u32,
}

impl MathLayoutCtx<'_> {
    fn next_item_id(&mut self) -> ItemId {
        let id = ItemId::from_span(self.span_id, *self.occ);
        *self.occ = self.occ.saturating_add(1);
        id
    }

    fn tag(&self) -> StructTag {
        StructTag::Formula {
            alt_latex: self.alt_latex.to_owned(),
        }
    }

    fn layout(&mut self, node: &MathNode, size: f32, display: bool) -> LaidOutMath {
        let size = size.max(4.0);
        match node {
            MathNode::Text(text) => self.layout_text(text, size),
            MathNode::Op(op) => {
                let pad = f64::from(size) * 0.22;
                let mut inner = self.layout_text(op, size);
                shift_items(&mut inner.items, pad, 0.0);
                inner.width += 2.0 * pad;
                inner
            }
            MathNode::Seq(children) => {
                let mut items = Vec::new();
                let mut x = 0.0f64;
                let mut ascent = f64::from(size) * 0.72;
                let mut descent = f64::from(size) * 0.22;
                for child in children {
                    let mut laid = self.layout(child, size, display);
                    shift_items(&mut laid.items, x, 0.0);
                    x += laid.width;
                    ascent = ascent.max(laid.ascent);
                    descent = descent.max(laid.descent);
                    items.extend(laid.items);
                }
                LaidOutMath {
                    items,
                    width: x,
                    ascent,
                    descent,
                }
            }
            MathNode::BigOp { symbol, sub, sup } => {
                let op_size = if display { size * 1.45 } else { size * 1.15 };
                let mut op = self.layout_text(symbol, op_size);
                let mut items = Vec::new();
                let script_size = (size * 0.65).max(5.0);

                if display {
                    let sup_laid = sup.as_ref().map(|n| self.layout(n, script_size, false));
                    let sub_laid = sub.as_ref().map(|n| self.layout(n, script_size, false));
                    let max_w = op
                        .width
                        .max(sup_laid.as_ref().map_or(0.0, |l| l.width))
                        .max(sub_laid.as_ref().map_or(0.0, |l| l.width));

                    let op_x = (max_w - op.width) * 0.5;
                    shift_items(&mut op.items, op_x, 0.0);
                    items.extend(op.items);
                    let mut ascent = op.ascent;
                    let mut descent = op.descent;

                    if let Some(mut s) = sup_laid {
                        let sx = (max_w - s.width) * 0.5;
                        let sy = -(op.ascent + s.descent + 1.5);
                        shift_items(&mut s.items, sx, sy);
                        ascent = ascent.max(op.ascent + s.total_height() + 1.5);
                        items.extend(s.items);
                    }
                    if let Some(mut s) = sub_laid {
                        let sx = (max_w - s.width) * 0.5;
                        let sy = op.descent + s.ascent + 1.5;
                        shift_items(&mut s.items, sx, sy);
                        descent = descent.max(op.descent + s.total_height() + 1.5);
                        items.extend(s.items);
                    }
                    LaidOutMath {
                        items,
                        width: max_w + 2.0,
                        ascent,
                        descent,
                    }
                } else {
                    items.extend(op.items);
                    let mut max_script_w = 0.0f64;
                    let mut ascent = op.ascent;
                    let mut descent = op.descent;
                    if let Some(n) = sup {
                        let mut s = self.layout(n, script_size, false);
                        shift_items(&mut s.items, op.width + 1.0, -(f64::from(size) * 0.42));
                        max_script_w = max_script_w.max(s.width);
                        ascent = ascent.max(s.ascent + f64::from(size) * 0.42);
                        items.extend(s.items);
                    }
                    if let Some(n) = sub {
                        let mut s = self.layout(n, script_size, false);
                        shift_items(&mut s.items, op.width + 1.0, f64::from(size) * 0.25);
                        max_script_w = max_script_w.max(s.width);
                        descent = descent.max(s.descent + f64::from(size) * 0.25);
                        items.extend(s.items);
                    }
                    LaidOutMath {
                        items,
                        width: op.width + max_script_w + 2.0,
                        ascent,
                        descent,
                    }
                }
            }
            MathNode::Script { base, sub, sup } => {
                let b = self.layout(base, size, display);
                let script_size = (size * 0.70).max(5.0);
                let mut items = b.items;
                let mut max_script_w = 0.0f64;
                let mut ascent = b.ascent;
                let mut descent = b.descent;
                let x_off = b.width + 0.5;

                if let Some(n) = sup {
                    let mut s = self.layout(n, script_size, false);
                    let shift_y = -(f64::from(size) * 0.38);
                    shift_items(&mut s.items, x_off, shift_y);
                    max_script_w = max_script_w.max(s.width);
                    ascent = ascent.max(s.ascent - shift_y);
                    items.extend(s.items);
                }
                if let Some(n) = sub {
                    let mut s = self.layout(n, script_size, false);
                    let shift_y = f64::from(size) * 0.22;
                    shift_items(&mut s.items, x_off, shift_y);
                    max_script_w = max_script_w.max(s.width);
                    descent = descent.max(s.descent + shift_y);
                    items.extend(s.items);
                }

                LaidOutMath {
                    items,
                    width: x_off + max_script_w + 0.5,
                    ascent,
                    descent,
                }
            }
            MathNode::Frac { num, den } => {
                let inner_size = if display {
                    size * 0.92
                } else {
                    (size * 0.72).max(5.5)
                };
                let mut n = self.layout(num, inner_size, false);
                let mut d = self.layout(den, inner_size, false);

                let pad = 2.5f64;
                let width = n.width.max(d.width) + 2.0 * pad;
                let axis_y = -(f64::from(size) * 0.26);
                let gap = 2.0f64;
                let rule_h = (f64::from(size) * 0.055).max(0.5);

                let num_y = axis_y - gap - n.descent;
                let den_y = axis_y + gap + d.ascent;
                shift_items(&mut n.items, (width - n.width) * 0.5, num_y);
                shift_items(&mut d.items, (width - d.width) * 0.5, den_y);

                let mut items = Vec::with_capacity(n.items.len() + d.items.len() + 1);
                items.extend(n.items);
                items.extend(d.items);

                // Emit fraction bar as a stroked PathItem.
                if let Ok(stroke) = StrokeStyle::solid(self.color, rule_h) {
                    let y = axis_y;
                    let path = PathItem {
                        commands: vec![
                            PathCmd::MoveTo(Point { x: 0.5, y }),
                            PathCmd::LineTo(Point { x: width - 0.5, y }),
                        ],
                        fill: None,
                        stroke: Some(stroke),
                    };
                    let bbox = Rect {
                        x: 0.5,
                        y: y - rule_h * 0.5,
                        width: (width - 1.0).max(0.0),
                        height: rule_h,
                    };
                    items.push(SceneItem {
                        id: self.next_item_id(),
                        bbox,
                        span: self.span_id,
                        struct_tag: Some(self.tag()),
                        kind: SceneKind::Path(path),
                    });
                }

                let ascent = (n.ascent - num_y).max(f64::from(size) * 0.72);
                let descent = (d.descent + den_y).max(f64::from(size) * 0.22);

                LaidOutMath {
                    items,
                    width,
                    ascent,
                    descent,
                }
            }
            MathNode::Sqrt { index, radicand } => {
                let mut rad = self.layout(radicand, size, display);
                let stroke_w = (f64::from(size) * 0.055).max(0.5);
                let mut x_off = 0.0f64;
                let mut items = Vec::new();
                let mut extra_ascent = 0.0f64;

                if let Some(idx_node) = index {
                    let mut idx = self.layout(idx_node, (size * 0.55).max(4.5), false);
                    let idx_y = -(rad.ascent * 0.55);
                    shift_items(&mut idx.items, 0.0, idx_y);
                    x_off = idx.width + 1.0;
                    extra_ascent = (idx.ascent - idx_y).max(0.0);
                    items.extend(idx.items);
                }

                let hook_w = f64::from(size) * 0.55;
                let top_y = -(rad.ascent + 2.2);
                let bot_y = rad.descent * 0.65;
                let mid_y = -(rad.ascent * 0.12);
                let right_x = x_off + hook_w + rad.width + 2.0;

                shift_items(&mut rad.items, x_off + hook_w + 0.5, 0.0);
                items.extend(rad.items);

                if let Ok(stroke) = StrokeStyle::solid(self.color, stroke_w) {
                    let p0 = Point { x: x_off, y: mid_y };
                    let p1 = Point {
                        x: x_off + hook_w * 0.35,
                        y: bot_y,
                    };
                    let p2 = Point {
                        x: x_off + hook_w,
                        y: top_y,
                    };
                    let p3 = Point {
                        x: right_x,
                        y: top_y,
                    };
                    let path = PathItem {
                        commands: vec![
                            PathCmd::MoveTo(p0),
                            PathCmd::LineTo(p1),
                            PathCmd::LineTo(p2),
                            PathCmd::LineTo(p3),
                        ],
                        fill: None,
                        stroke: Some(stroke),
                    };
                    let bbox = Rect {
                        x: x_off,
                        y: top_y - stroke_w * 0.5,
                        width: (right_x - x_off).max(0.0),
                        height: (bot_y - top_y + stroke_w).max(0.0),
                    };
                    items.push(SceneItem {
                        id: self.next_item_id(),
                        bbox,
                        span: self.span_id,
                        struct_tag: Some(self.tag()),
                        kind: SceneKind::Path(path),
                    });
                }

                LaidOutMath {
                    items,
                    width: right_x + 1.0,
                    ascent: (rad.ascent + 3.0).max(extra_ascent),
                    descent: rad.descent.max(bot_y),
                }
            }
            MathNode::AlignRows(rows) => {
                let mut items = Vec::new();
                let mut y = 0.0f64;
                let mut max_w = 0.0f64;
                let row_gap = f64::from(size) * 0.55;
                let mut total_ascent = 0.0f64;
                let mut last_descent = 0.0f64;

                for (r_idx, row) in rows.iter().enumerate() {
                    let mut x = 0.0f64;
                    let mut row_items = Vec::new();
                    let mut row_asc = f64::from(size) * 0.72;
                    let mut row_desc = f64::from(size) * 0.22;
                    for cell in row {
                        let mut c = self.layout(cell, size, display);
                        shift_items(&mut c.items, x, 0.0);
                        x += c.width + 4.0;
                        row_asc = row_asc.max(c.ascent);
                        row_desc = row_desc.max(c.descent);
                        row_items.extend(c.items);
                    }
                    if r_idx == 0 {
                        total_ascent = row_asc;
                    } else {
                        y += row_asc + row_gap;
                    }
                    shift_items(&mut row_items, 0.0, y);
                    items.extend(row_items);
                    last_descent = row_desc;
                    max_w = max_w.max(x);
                    y += row_desc;
                }

                LaidOutMath {
                    items,
                    width: max_w,
                    ascent: total_ascent,
                    descent: (y - total_ascent).max(last_descent),
                }
            }
        }
    }

    fn layout_text(&mut self, text: &str, size: f32) -> LaidOutMath {
        if text.is_empty() {
            return LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: f64::from(size) * 0.72,
                descent: f64::from(size) * 0.20,
            };
        }
        let shaped = shape_text_run(self.font_bytes, size, text);
        let width = f64::from(shaped.total_advance_pt);
        let ascent = f64::from(size) * 0.75;
        let descent = f64::from(size) * 0.22;
        let run = GlyphRun {
            font: self.font_id,
            font_size_pt: size,
            color: self.color,
            origin: Point { x: 0.0, y: 0.0 },
            glyphs: shaped.glyphs,
        };
        let bbox = Rect {
            x: 0.0,
            y: -ascent,
            width: width.max(0.0),
            height: ascent + descent,
        };
        let item = SceneItem {
            id: self.next_item_id(),
            bbox,
            span: self.span_id,
            struct_tag: Some(self.tag()),
            kind: SceneKind::GlyphRun(run),
        };
        LaidOutMath {
            items: vec![item],
            width,
            ascent,
            descent,
        }
    }
}

pub(crate) fn shift_items(items: &mut [SceneItem], dx: f64, dy: f64) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    for item in items {
        item.bbox.x += dx;
        item.bbox.y += dy;
        match &mut item.kind {
            SceneKind::GlyphRun(run) => {
                run.origin.x += dx;
                run.origin.y += dy;
            }
            SceneKind::Path(path) => {
                for cmd in &mut path.commands {
                    match cmd {
                        PathCmd::MoveTo(p) | PathCmd::LineTo(p) => {
                            p.x += dx;
                            p.y += dy;
                        }
                        PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                            ctrl1.x += dx;
                            ctrl1.y += dy;
                            ctrl2.x += dx;
                            ctrl2.y += dy;
                            to.x += dx;
                            to.y += dy;
                        }
                        PathCmd::Close => {}
                    }
                }
            }
            SceneKind::Image(img) => {
                img.dest_rect.x += dx;
                img.dest_rect.y += dy;
            }
            SceneKind::LinkAnnotation(link) => {
                link.rect.x += dx;
                link.rect.y += dy;
            }
            SceneKind::Group(g) => {
                shift_items(&mut g.children, dx, dy);
            }
        }
    }
}
