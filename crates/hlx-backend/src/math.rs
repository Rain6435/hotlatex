use hlx_scene::{
    Color, FillRule, FillStyle, FontId, GlyphRun, ItemId, LineCap, LineJoin, PathCmd, PathItem,
    Point, Rect, SceneItem, SceneKind, StrokeStyle, StructTag, path_bounds,
};
use hlx_span::SpanId;
use ttf_parser::Face as TtfFace;

use crate::diagnostics::DiagnosticCode;
use crate::font::shape_text_run;

/// Deepest nesting of groups and commands the math parser recurses into. Deeper input is cut off
/// with a diagnostic, so that a stack overflow cannot abort the process.
const MAX_MATH_NESTING: usize = 64;

/// Non-fatal diagnostic reported while parsing a math expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MathDiagnostic {
    /// Byte offset relative to the start of the math expression string.
    pub(crate) offset: usize,
    pub(crate) code: DiagnosticCode,
    pub(crate) message: String,
}

/// Supported stretchy or sized delimiter kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DelimKind {
    ParenLeft,
    ParenRight,
    BracketLeft,
    BracketRight,
    BraceLeft,
    BraceRight,
    Vert,
    DoubleVert,
    AngleLeft,
    AngleRight,
    FloorLeft,
    FloorRight,
    CeilLeft,
    CeilRight,
    Slash,
    Backslash,
    None,
}

impl DelimKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::ParenLeft => "(",
            Self::ParenRight => ")",
            Self::BracketLeft => "[",
            Self::BracketRight => "]",
            Self::BraceLeft => "{",
            Self::BraceRight => "}",
            Self::Vert => "|",
            Self::DoubleVert => "‖",
            Self::AngleLeft => "⟨",
            Self::AngleRight => "⟩",
            Self::FloorLeft => "⌊",
            Self::FloorRight => "⌋",
            Self::CeilLeft => "⌈",
            Self::CeilRight => "⌉",
            Self::Slash => "/",
            Self::Backslash => "\\",
            Self::None => "",
        }
    }
}

/// Matrix / piecewise environment variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MatrixKind {
    Plain,
    Paren,
    Bracket,
    Brace,
    Vert,
    DoubleVert,
    Small,
    Cases,
}

impl MatrixKind {
    fn from_env_name(name: &str) -> Option<Self> {
        Some(match name {
            "matrix" | "array" => Self::Plain,
            "pmatrix" => Self::Paren,
            "bmatrix" => Self::Bracket,
            "Bmatrix" => Self::Brace,
            "vmatrix" => Self::Vert,
            "Vmatrix" => Self::DoubleVert,
            "smallmatrix" => Self::Small,
            "cases" => Self::Cases,
            _ => return None,
        })
    }

    fn delimiters(self) -> (DelimKind, DelimKind) {
        match self {
            Self::Plain | Self::Small => (DelimKind::None, DelimKind::None),
            Self::Paren => (DelimKind::ParenLeft, DelimKind::ParenRight),
            Self::Bracket => (DelimKind::BracketLeft, DelimKind::BracketRight),
            Self::Brace => (DelimKind::BraceLeft, DelimKind::BraceRight),
            Self::Vert => (DelimKind::Vert, DelimKind::Vert),
            Self::DoubleVert => (DelimKind::DoubleVert, DelimKind::DoubleVert),
            Self::Cases => (DelimKind::BraceLeft, DelimKind::None),
        }
    }
}

/// Math accent and over/under construction kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AccentKind {
    Hat,
    WideHat,
    Bar,
    Overline,
    Underline,
    Tilde,
    WideTilde,
    Vec,
    Dot,
    Ddot,
    Overbrace,
    Underbrace,
}

/// Active font/style family inside math mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MathFontStyle {
    Normal,
    Roman,
    Bold,
    Italic,
    Calligraphic,
    Blackboard,
    Text,
}

/// Cell inside a matrix or multi-row math environment carrying its relative source byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MathCell {
    pub(crate) offset: usize,
    pub(crate) node: MathNode,
}

/// Parsed AST node for inline and display LaTeX math.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MathNode {
    /// Sequence of adjacent math atoms.
    Seq(Vec<MathNode>),
    /// Plain symbol or variable text.
    Text(String),
    /// Explicitly styled text run (preserving whitespace for `\text{...}`).
    StyledText { style: MathFontStyle, text: String },
    /// Style scope (`\mathbf{...}`, `\mathbb{...}`, `\mathcal{...}`, etc.).
    Styled {
        style: MathFontStyle,
        inner: Box<MathNode>,
    },
    /// Operator symbol with surrounding math spacing.
    Op(String),
    /// Explicit horizontal space in thousandths of `1 em` (can be negative for `\!`).
    Space(i32),
    /// Large operator (`\sum`, `\int`, `\lim`, etc.) optionally carrying limits.
    BigOp {
        symbol: String,
        is_text_op: bool,
        default_limits: bool,
        limits_override: Option<bool>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// Superscript / subscript attachment.
    Script {
        base: Box<MathNode>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// `\frac{num}{den}` or `\binom{num}{den}` (`has_bar = false`).
    Frac {
        num: Box<MathNode>,
        den: Box<MathNode>,
        has_bar: bool,
    },
    /// `\sqrt[index]{radicand}`.
    Sqrt {
        index: Option<Box<MathNode>>,
        radicand: Box<MathNode>,
    },
    /// `\left<delim> ... \right<delim>`.
    Delimited {
        left: DelimKind,
        right: DelimKind,
        body: Box<MathNode>,
    },
    /// `\big` / `\Big` / `\bigg` / `\Bigg` delimiter sized by `scale_milli` (in thousandths of `em`).
    SizedDelim { kind: DelimKind, scale_milli: u32 },
    /// Matrix or piecewise `cases` environment.
    Matrix {
        kind: MatrixKind,
        rows: Vec<Vec<MathCell>>,
    },
    /// Math accent or over/under brace construction.
    Accent {
        kind: AccentKind,
        base: Box<MathNode>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// `\overset` / `\underset` / `\stackrel`.
    OverUnder {
        base: Box<MathNode>,
        over: Option<Box<MathNode>>,
        under: Option<Box<MathNode>>,
    },
    /// Inline display-style switch (`\displaystyle`, `\textstyle`).
    DisplayStyle(bool),
    /// Nested `aligned` / `gathered` / `split` rows separated by `\\` and `&`.
    AlignRows(Vec<Vec<MathCell>>),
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
    /// Tight visual top Y (negative relative to baseline) used for snug accent placement.
    pub(crate) visual_top: f64,
}

impl LaidOutMath {
    pub(crate) fn total_height(&self) -> f64 {
        self.ascent + self.descent
    }
}

/// Font IDs required by math layout for symbols, upright `\text`, bold `\mathbf`, and italic `\mathit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MathFontIds {
    pub(crate) math: FontId,
    pub(crate) regular: FontId,
    pub(crate) bold: FontId,
    pub(crate) italic: FontId,
    /// Has many symbols that the serif fonts lack.
    pub(crate) mono: FontId,
}

/// Borrowed font byte slices paired with [`MathFontIds`].
pub(crate) struct MathFontData<'a> {
    pub(crate) ids: MathFontIds,
    pub(crate) math_bytes: &'a [u8],
    pub(crate) regular_bytes: &'a [u8],
    pub(crate) bold_bytes: &'a [u8],
    pub(crate) italic_bytes: &'a [u8],
    pub(crate) mono_bytes: &'a [u8],
}

/// Maps byte offsets inside a math expression back to line-level [`SpanId`]s.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SpanResolver<'a> {
    pub(crate) default_span: SpanId,
    /// Sorted `(rel_byte_offset, SpanId)` entries relative to the start of the math string.
    pub(crate) line_spans: &'a [(usize, SpanId)],
}

impl<'a> SpanResolver<'a> {
    pub(crate) fn single(span: SpanId) -> Self {
        Self {
            default_span: span,
            line_spans: &[],
        }
    }

    pub(crate) fn resolve(&self, rel_offset: usize) -> SpanId {
        if let Some((_, sid)) = self
            .line_spans
            .iter()
            .rev()
            .find(|&&(start, _)| start <= rel_offset)
        {
            *sid
        } else {
            self.default_span
        }
    }
}

/// Returns the text that the built-in command `cmd` (without leading `\`) draws by itself, such as
/// `"α"` for `alpha`, `"∑"` for `sum`, or `"sin"` for `sin`.
///
/// Returns `None` for commands that only affect their arguments and for unknown commands.
#[must_use]
pub fn command_rendered_text(cmd: &str) -> Option<&'static str> {
    match cmd {
        "LaTeX" => Some("LaTeX"),
        "TeX" => Some("TeX"),
        "sqrt" => Some("√"),
        _ => math_symbol_unicode(cmd)
            .or_else(|| big_op_spec(cmd).map(|(symbol, _, _)| symbol))
            .or_else(|| upright_word_op(cmd)),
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
        "epsilon" => "ϵ",
        "varepsilon" => "ε",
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
        "varpi" => "ϖ",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "ϕ",
        "varphi" => "φ",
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
        "mp" => "∓",
        "times" => "×",
        "div" => "÷",
        "cdot" => "⋅",
        "ast" => "∗",
        "star" => "⋆",
        "circ" => "∘",
        "bullet" => "•",
        "oplus" => "⊕",
        "otimes" => "⊗",
        "odot" => "⊙",
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "neq" | "ne" => "≠",
        "ll" => "≪",
        "gg" => "≫",
        "approx" => "≈",
        "cong" => "≅",
        "simeq" => "≃",
        "equiv" => "≡",
        "sim" => "∼",
        "propto" => "∝",
        "asymp" => "≍",
        "doteq" => "≐",
        "partial" => "∂",
        "nabla" => "∇",
        "in" => "∈",
        "notin" => "∉",
        "ni" => "∋",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "setminus" => "∖",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "mapsto" => "↦",
        "hookrightarrow" => "↪",
        "ldots" | "dots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "prime" => "′",
        "ell" => "ℓ",
        "hbar" => "ℏ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "aleph" => "ℵ",
        "angle" => "∠",
        "triangle" => "△",
        "top" => "⊤",
        "bot" | "perp" => "⊥",
        "parallel" => "∥",
        "mid" => "∣",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "{" => "{",
        "}" => "}",
        "|" => "‖",
        "%" => "%",
        "$" => "$",
        "&" => "&",
        "#" => "#",
        "_" => "_",
        "backslash" => "\\",
        "lVert" | "rVert" | "Vert" => "‖",
        "lvert" | "rvert" | "vert" => "|",
        "lbrace" => "{",
        "rbrace" => "}",
        "lbrack" => "[",
        "rbrack" => "]",
        "colon" => ":",
        "lt" => "<",
        "gt" => ">",
        "dotsc" | "dotso" => "…",
        "dotsb" | "dotsm" | "dotsi" => "⋯",
        "degree" => "°",
        "dagger" => "†",
        "ddagger" => "‡",
        "square" | "Box" | "qed" => "□",
        "bigstar" => "★",
        "diamond" => "⋄",
        "surd" => "√",
        "imath" => "ı",
        "jmath" => "ȷ",
        "complement" => "∁",
        "therefore" => "∴",
        "because" => "∵",
        "gets" => "←",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "updownarrow" => "↕",
        "Uparrow" => "⇑",
        "Downarrow" => "⇓",
        "nearrow" => "↗",
        "searrow" => "↘",
        "swarrow" => "↙",
        "nwarrow" => "↖",
        "leftrightarrows" => "⇆",
        "rightleftharpoons" => "⇌",
        "rightharpoonup" => "⇀",
        "hookleftarrow" => "↩",
        "rightsquigarrow" | "leadsto" => "⇝",
        "longrightarrow" => "⟶",
        "longleftarrow" => "⟵",
        "longleftrightarrow" => "⟷",
        "longmapsto" => "⟼",
        "Longrightarrow" => "⟹",
        "Longleftarrow" => "⟸",
        "Longleftrightarrow" => "⟺",
        "ominus" => "⊖",
        "oslash" => "⊘",
        "uplus" => "⊎",
        "sqcup" => "⊔",
        "sqcap" => "⊓",
        "vdash" => "⊢",
        "dashv" => "⊣",
        "models" | "vDash" => "⊨",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "⪯",
        "succeq" => "⪰",
        "lesssim" => "≲",
        "gtrsim" => "≳",
        "leqslant" => "⩽",
        "geqslant" => "⩾",
        "subsetneq" => "⊊",
        "supsetneq" => "⊋",
        "nsubseteq" => "⊈",
        "triangleq" => "≜",
        "coloneqq" | "coloneq" => "≔",
        "nmid" => "∤",
        "trianglelefteq" => "⊴",
        "triangleleft" => "◁",
        "triangleright" => "▷",
        "ltimes" => "⋉",
        "rtimes" => "⋊",
        _ => return None,
    })
}

/// Returns `(symbol, is_text_op, default_limits)` for known big/word operators.
fn big_op_spec(cmd: &str) -> Option<(&'static str, bool, bool)> {
    Some(match cmd {
        "sum" => ("∑", false, true),
        "prod" => ("∏", false, true),
        "coprod" => ("∐", false, true),
        "int" => ("∫", false, false),
        "iint" => ("∬", false, false),
        "iiint" => ("∭", false, false),
        "oint" => ("∮", false, false),
        "bigcup" => ("⋃", false, true),
        "bigcap" => ("⋂", false, true),
        "bigoplus" => ("⊕", false, true),
        "bigotimes" => ("⊗", false, true),
        "bigvee" => ("∨", false, true),
        "bigwedge" => ("∧", false, true),
        "bigsqcup" => ("⊔", false, true),
        "lim" => ("lim", true, true),
        "limsup" => ("lim sup", true, true),
        "liminf" => ("lim inf", true, true),
        "sup" => ("sup", true, true),
        "inf" => ("inf", true, true),
        "max" => ("max", true, true),
        "min" => ("min", true, true),
        "argmin" => ("arg min", true, true),
        "argmax" => ("arg max", true, true),
        "det" => ("det", true, true),
        "gcd" => ("gcd", true, true),
        "Pr" => ("Pr", true, true),
        _ => return None,
    })
}

fn upright_word_op(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "cot" => "cot",
        "sec" => "sec",
        "csc" => "csc",
        "arcsin" => "arcsin",
        "arccos" => "arccos",
        "arctan" => "arctan",
        "sinh" => "sinh",
        "cosh" => "cosh",
        "tanh" => "tanh",
        "log" => "log",
        "ln" => "ln",
        "lg" => "lg",
        "exp" => "exp",
        "dim" => "dim",
        "ker" => "ker",
        "hom" => "hom",
        "deg" => "deg",
        "arg" => "arg",
        "mod" => "mod",
        "bmod" => "mod",
        _ => return None,
    })
}

fn accent_kind_for_cmd(cmd: &str) -> Option<AccentKind> {
    Some(match cmd {
        "hat" => AccentKind::Hat,
        "widehat" => AccentKind::WideHat,
        "bar" => AccentKind::Bar,
        "overline" => AccentKind::Overline,
        "underline" => AccentKind::Underline,
        "tilde" => AccentKind::Tilde,
        "widetilde" => AccentKind::WideTilde,
        "vec" => AccentKind::Vec,
        "dot" => AccentKind::Dot,
        "ddot" => AccentKind::Ddot,
        "overbrace" => AccentKind::Overbrace,
        "underbrace" => AccentKind::Underbrace,
        _ => return None,
    })
}

fn space_milli_em_for_cmd(cmd: &str) -> Option<i32> {
    Some(match cmd {
        "," | "thinspace" => 167,
        ":" | ">" | "medspace" => 222,
        ";" | "thickspace" => 278,
        "!" | "negthinspace" => -167,
        "quad" => 1000,
        "qquad" => 2000,
        " " => 333,
        _ => return None,
    })
}

fn delim_scale_milli_for_cmd(cmd: &str) -> Option<u32> {
    Some(match cmd {
        "big" | "bigl" | "bigr" | "bigm" => 1200,
        "Big" | "Bigl" | "Bigr" | "Bigm" => 1600,
        "bigg" | "biggl" | "biggr" | "biggm" => 2000,
        "Bigg" | "Biggl" | "Biggr" | "Biggm" => 2400,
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
            | "≪"
            | "≫"
            | "≈"
            | "≅"
            | "≃"
            | "≡"
            | "∼"
            | "∝"
            | "≍"
            | "≐"
            | "±"
            | "∓"
            | "×"
            | "÷"
            | "⋅"
            | "∗"
            | "⋆"
            | "∘"
            | "⊕"
            | "⊗"
            | "⊙"
            | "∈"
            | "∉"
            | "∋"
            | "⊂"
            | "⊆"
            | "⊃"
            | "⊇"
            | "∪"
            | "∩"
            | "∖"
            | "→"
            | "←"
            | "↔"
            | "⇒"
            | "⇐"
            | "⇔"
            | "↦"
            | "∧"
            | "∨"
            | "∣"
            | "⊖"
            | "⊘"
            | "⊎"
            | "⊔"
            | "⊓"
            | "⊢"
            | "⊣"
            | "⊨"
            | "≺"
            | "≻"
            | "⪯"
            | "⪰"
            | "≲"
            | "≳"
            | "⩽"
            | "⩾"
            | "⊊"
            | "⊋"
            | "⊈"
            | "≜"
            | "≔"
            | "∤"
            | "⊴"
            | "⋉"
            | "⋊"
            | "⟶"
            | "⟵"
            | "⟷"
            | "⟼"
            | "⟹"
            | "⟸"
            | "⟺"
            | "⇌"
            | "⇀"
            | "↩"
            | "⇝"
    )
}

/// Splits `src` on top-level `\\` row separators (at brace depth 0 and `\begin...\end` depth 0),
/// skipping optional `[...]` spacing arguments after `\\` and ignoring `%` line comments.
/// Returns `(byte_offset_in_src, slice)` for each non-empty trailing/body row.
pub(crate) fn split_top_level_rows(src: &str) -> Vec<(usize, &str)> {
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut brace_depth = 0usize;
    let mut env_depth = 0usize;
    let mut i = 0usize;

    while i < src.len() {
        let Some(rest) = src.get(i..) else {
            break;
        };
        let b = rest.as_bytes()[0];
        match b {
            b'%' => {
                if let Some(nl) = rest.find('\n') {
                    i += nl + 1;
                } else {
                    break;
                }
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'\\' => {
                if rest.starts_with("\\\\") {
                    if brace_depth == 0 && env_depth == 0 {
                        let raw = &src[row_start..i];
                        let lead = raw.len() - raw.trim_start().len();
                        let trimmed = raw.trim();
                        rows.push((row_start + lead, trimmed));
                        i += 2;
                        // Skip optional `[dim]` after `\\`.
                        let after_ws = src.get(i..).unwrap_or("");
                        let ws_len = after_ws.len() - after_ws.trim_start().len();
                        if after_ws[ws_len..].starts_with('[')
                            && let Some(close) = after_ws[ws_len..].find(']')
                        {
                            i += ws_len + close + 1;
                        }
                        row_start = i;
                        continue;
                    }
                    i += 2;
                } else if rest.starts_with("\\begin{") {
                    env_depth += 1;
                    i += "\\begin{".len();
                } else if rest.starts_with("\\end{") {
                    env_depth = env_depth.saturating_sub(1);
                    i += "\\end{".len();
                } else {
                    i += command_len_at(rest);
                }
            }
            _ => {
                let ch = rest.chars().next().map_or(1, char::len_utf8);
                i += ch;
            }
        }
    }

    if row_start <= src.len() {
        let raw = &src[row_start..];
        let lead = raw.len() - raw.trim_start().len();
        let trimmed = raw.trim();
        if !trimmed.is_empty() || rows.is_empty() {
            rows.push((row_start + lead, trimmed));
        }
    }

    rows
}

/// Splits a single row on top-level `&` separators (at brace depth 0 and `\begin...\end` depth 0).
pub(crate) fn split_top_level_cols(src: &str) -> Vec<(usize, &str)> {
    let mut cols = Vec::new();
    let mut col_start = 0usize;
    let mut brace_depth = 0usize;
    let mut env_depth = 0usize;
    let mut i = 0usize;

    while i < src.len() {
        let Some(rest) = src.get(i..) else {
            break;
        };
        let b = rest.as_bytes()[0];
        match b {
            b'%' => {
                if let Some(nl) = rest.find('\n') {
                    i += nl + 1;
                } else {
                    break;
                }
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'&' if brace_depth == 0 && env_depth == 0 => {
                let raw = &src[col_start..i];
                let lead = raw.len() - raw.trim_start().len();
                cols.push((col_start + lead, raw.trim()));
                i += 1;
                col_start = i;
            }
            b'\\' => {
                if rest.starts_with("\\begin{") {
                    env_depth += 1;
                    i += "\\begin{".len();
                } else if rest.starts_with("\\end{") {
                    env_depth = env_depth.saturating_sub(1);
                    i += "\\end{".len();
                } else {
                    i += command_len_at(rest);
                }
            }
            _ => {
                let ch = rest.chars().next().map_or(1, char::len_utf8);
                i += ch;
            }
        }
    }

    let raw = &src[col_start..];
    let lead = raw.len() - raw.trim_start().len();
    cols.push((col_start + lead, raw.trim()));
    cols
}

fn command_len_at(rest: &str) -> usize {
    let bytes = rest.as_bytes();
    if bytes.len() < 2 {
        return bytes.len();
    }
    if bytes[1].is_ascii_alphabetic() {
        let mut idx = 2usize;
        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        idx
    } else if bytes[1].is_ascii() {
        2
    } else {
        rest[1..].chars().next().map_or(1, |c| 1 + c.len_utf8())
    }
}

/// Parses a LaTeX math expression string into a [`MathNode`] AST and collects any non-fatal
/// syntax diagnostics (such as mismatched `\left`/`\right` or unclosed math environments).
pub(crate) fn parse_math_with_diags(latex: &str) -> (MathNode, Vec<MathDiagnostic>) {
    let top_rows = split_top_level_rows(latex);
    if top_rows.len() > 1 {
        let mut parsed_rows = Vec::with_capacity(top_rows.len());
        let mut all_diags = Vec::new();
        for (row_off, row_src) in top_rows {
            if row_src.is_empty() {
                continue;
            }
            let cols = split_top_level_cols(row_src);
            let mut row_cells = Vec::with_capacity(cols.len());
            for (col_off, col_src) in cols {
                let mut parser = MathParser::new(col_src);
                let node = parser.parse_seq(SeqStop::Eof);
                for mut d in parser.diagnostics {
                    d.offset = d.offset.saturating_add(row_off).saturating_add(col_off);
                    all_diags.push(d);
                }
                row_cells.push(MathCell {
                    offset: row_off.saturating_add(col_off),
                    node,
                });
            }
            if !row_cells.is_empty() {
                parsed_rows.push(row_cells);
            }
        }
        if !parsed_rows.is_empty() {
            return (MathNode::AlignRows(parsed_rows), all_diags);
        }
    }

    let mut parser = MathParser::new(latex);
    let node = parser.parse_seq(SeqStop::Eof);
    (node, parser.diagnostics)
}

/// Parses a LaTeX math expression string into a [`MathNode`] AST without panicking.
pub(crate) fn parse_math(latex: &str) -> MathNode {
    parse_math_with_diags(latex).0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqStop<'a> {
    Eof,
    Brace,
    Bracket,
    RightDelim,
    EnvEnd(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Eof,
    Matched,
    RightDelim,
    CellSep,
    RowSep,
    OuterBoundary,
}

struct MathParser<'a> {
    src: &'a str,
    pos: usize,
    diagnostics: Vec<MathDiagnostic>,
    /// Number of atoms being parsed, one per level of recursion.
    depth: usize,
    nesting_reported: bool,
}

impl<'a> MathParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            diagnostics: Vec::new(),
            depth: 0,
            nesting_reported: false,
        }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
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
            } else if ch == '%' {
                let rest = self.rest();
                if let Some(nl) = rest.find('\n') {
                    self.pos += nl + 1;
                } else {
                    self.pos = self.src.len();
                }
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

    fn peek_command_name(&self) -> Option<&'a str> {
        let mut idx = self.pos;
        while let Some(ch) = self.src.get(idx..)?.chars().next() {
            if ch.is_whitespace() {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        let rest = self.src.get(idx..)?;
        if !rest.starts_with('\\') {
            return None;
        }
        let after = &rest[1..];
        let first = after.chars().next()?;
        if first.is_ascii_alphabetic() {
            let len = after
                .char_indices()
                .take_while(|&(_, c)| c.is_ascii_alphabetic())
                .last()
                .map_or(0, |(i, c)| i + c.len_utf8());
            Some(&after[..len])
        } else {
            Some(&after[..first.len_utf8()])
        }
    }

    fn consume_star(&mut self) -> bool {
        if self.peek() == Some('*') {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_raw_braced_text(&mut self) -> String {
        self.skip_ws();
        if self.peek() != Some('{') {
            return self
                .peek()
                .map(|c| {
                    self.bump();
                    c.to_string()
                })
                .unwrap_or_default();
        }
        self.bump(); // '{'
        let start = self.pos;
        let mut depth = 1usize;
        let mut escaped = false;
        while let Some(ch) = self.peek() {
            if escaped {
                escaped = false;
                self.pos += ch.len_utf8();
                continue;
            }
            match ch {
                '\\' => {
                    escaped = true;
                    self.pos += 1;
                }
                '{' => {
                    depth += 1;
                    self.pos += 1;
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let out = self.src.get(start..self.pos).unwrap_or("").to_owned();
                        self.pos += 1;
                        return out;
                    }
                    self.pos += 1;
                }
                _ => {
                    self.pos += ch.len_utf8();
                }
            }
        }
        self.src.get(start..self.pos).unwrap_or("").to_owned()
    }

    fn parse_group_or_atom(&mut self) -> MathNode {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.bump();
                self.parse_seq(SeqStop::Brace)
            }
            _ => self
                .parse_single_atom(SeqStop::Eof)
                .unwrap_or_else(|| MathNode::Text(String::new())),
        }
    }

    fn parse_bracket_opt(&mut self) -> Option<MathNode> {
        self.skip_ws();
        if self.peek() == Some('[') {
            self.bump();
            Some(self.parse_seq(SeqStop::Bracket))
        } else {
            None
        }
    }

    fn parse_delim_token(&mut self) -> Option<DelimKind> {
        self.skip_ws();
        let ch = self.peek()?;
        match ch {
            '(' => {
                self.bump();
                Some(DelimKind::ParenLeft)
            }
            ')' => {
                self.bump();
                Some(DelimKind::ParenRight)
            }
            '[' => {
                self.bump();
                Some(DelimKind::BracketLeft)
            }
            ']' => {
                self.bump();
                Some(DelimKind::BracketRight)
            }
            '|' => {
                self.bump();
                Some(DelimKind::Vert)
            }
            '.' => {
                self.bump();
                Some(DelimKind::None)
            }
            '<' => {
                self.bump();
                Some(DelimKind::AngleLeft)
            }
            '>' => {
                self.bump();
                Some(DelimKind::AngleRight)
            }
            '/' => {
                self.bump();
                Some(DelimKind::Slash)
            }
            '\\' => {
                let save = self.pos;
                self.bump();
                let cmd = self.read_command_name();
                match cmd {
                    "{" => Some(DelimKind::BraceLeft),
                    "}" => Some(DelimKind::BraceRight),
                    "|" => Some(DelimKind::DoubleVert),
                    "langle" => Some(DelimKind::AngleLeft),
                    "rangle" => Some(DelimKind::AngleRight),
                    "lfloor" => Some(DelimKind::FloorLeft),
                    "rfloor" => Some(DelimKind::FloorRight),
                    "lceil" => Some(DelimKind::CeilLeft),
                    "rceil" => Some(DelimKind::CeilRight),
                    "backslash" => Some(DelimKind::Backslash),
                    "lVert" | "rVert" | "Vert" => Some(DelimKind::DoubleVert),
                    "lvert" | "rvert" | "vert" => Some(DelimKind::Vert),
                    "lbrace" => Some(DelimKind::BraceLeft),
                    "rbrace" => Some(DelimKind::BraceRight),
                    "lbrack" => Some(DelimKind::BracketLeft),
                    "rbrack" => Some(DelimKind::BracketRight),
                    _ => {
                        self.pos = save;
                        None
                    }
                }
            }
            _ => None,
        }
    }

    fn parse_seq(&mut self, stop: SeqStop<'_>) -> MathNode {
        let (node, _) = self.parse_seq_inner(stop, false);
        node
    }

    fn parse_seq_inner(
        &mut self,
        stop: SeqStop<'_>,
        stop_on_cell_row: bool,
    ) -> (MathNode, StopReason) {
        let mut nodes = Vec::new();
        let mut reason = StopReason::Eof;

        while self.pos < self.src.len() {
            self.skip_ws();
            let rest = self.rest();
            let Some(ch) = rest.chars().next() else {
                break;
            };

            match (stop, ch) {
                (SeqStop::Brace, '}') => {
                    self.bump();
                    reason = StopReason::Matched;
                    break;
                }
                (SeqStop::Bracket, ']') => {
                    self.bump();
                    reason = StopReason::Matched;
                    break;
                }
                (_, '}') => {
                    if stop == SeqStop::RightDelim || matches!(stop, SeqStop::EnvEnd(_)) {
                        reason = StopReason::OuterBoundary;
                        break;
                    }
                    self.bump();
                    reason = StopReason::Matched;
                    break;
                }
                _ => {}
            }

            if stop_on_cell_row {
                if ch == '&' {
                    reason = StopReason::CellSep;
                    break;
                }
                if rest.starts_with("\\\\") {
                    reason = StopReason::RowSep;
                    break;
                }
            }

            if ch == '\\' {
                if let SeqStop::EnvEnd(env_name) = stop
                    && let Some((end_name, end_len)) = match_env_tag(rest, "\\end")
                {
                    if end_name == env_name {
                        self.pos += end_len;
                        reason = StopReason::Matched;
                        break;
                    }
                    reason = StopReason::OuterBoundary;
                    break;
                }
                if let Some(cmd) = self.peek_command_name()
                    && cmd == "right"
                {
                    if stop == SeqStop::RightDelim {
                        self.bump(); // `\`
                        let _ = self.read_command_name(); // `right`
                        reason = StopReason::RightDelim;
                        break;
                    }
                    if matches!(stop, SeqStop::EnvEnd(_)) {
                        // Stray `\right` inside an env: handle below without breaking env.
                    }
                }
                if matches!(stop, SeqStop::RightDelim) && match_env_tag(rest, "\\end").is_some() {
                    reason = StopReason::OuterBoundary;
                    break;
                }
            }

            let Some(mut atom) = self.parse_single_atom(stop) else {
                break;
            };

            if let MathNode::Op(ref s) = atom
                && (s == "−" || s == "+")
            {
                let is_unary = nodes.is_empty()
                    || matches!(
                        nodes.last(),
                        Some(MathNode::Op(_)) | Some(MathNode::SizedDelim { .. })
                    )
                    || matches!(
                        nodes.last(),
                        Some(MathNode::Text(t)) if matches!(t.as_str(), "(" | "[" | "," | ";")
                    );
                if is_unary {
                    atom = MathNode::Text(s.clone());
                }
            }

            // Collect optional `\limits` / `\nolimits`, subscripts, and superscripts in any order.
            let mut sub: Option<MathNode> = None;
            let mut sup: Option<MathNode> = None;
            let mut limits_override: Option<bool> = None;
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
                    Some('\\') => match self.peek_command_name() {
                        Some("limits") => {
                            self.bump();
                            let _ = self.read_command_name();
                            limits_override = Some(true);
                        }
                        Some("nolimits") => {
                            self.bump();
                            let _ = self.read_command_name();
                            limits_override = Some(false);
                        }
                        _ => break,
                    },
                    _ => break,
                }
            }

            if sub.is_some() || sup.is_some() || limits_override.is_some() {
                atom = match atom {
                    MathNode::BigOp {
                        symbol,
                        is_text_op,
                        default_limits,
                        limits_override: existing_lim,
                        sub: existing_sub,
                        sup: existing_sup,
                    } => MathNode::BigOp {
                        symbol,
                        is_text_op,
                        default_limits,
                        limits_override: limits_override.or(existing_lim),
                        sub: sub.or_else(|| existing_sub.map(|b| *b)).map(Box::new),
                        sup: sup.or_else(|| existing_sup.map(|b| *b)).map(Box::new),
                    },
                    MathNode::Accent {
                        kind: kind @ (AccentKind::Overbrace | AccentKind::Underbrace),
                        base,
                        sub: existing_sub,
                        sup: existing_sup,
                    } => MathNode::Accent {
                        kind,
                        base,
                        sub: sub.or_else(|| existing_sub.map(|b| *b)).map(Box::new),
                        sup: sup.or_else(|| existing_sup.map(|b| *b)).map(Box::new),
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

        let out = if nodes.len() == 1 {
            nodes.pop().unwrap_or_else(|| MathNode::Text(String::new()))
        } else {
            MathNode::Seq(nodes)
        };
        (out, reason)
    }

    fn parse_single_atom(&mut self, stop: SeqStop<'_>) -> Option<MathNode> {
        if self.depth >= MAX_MATH_NESTING {
            if !self.nesting_reported {
                self.nesting_reported = true;
                self.diagnostics.push(MathDiagnostic {
                    offset: self.pos,
                    code: DiagnosticCode::MacroRecursionLimit,
                    message: format!("math is nested more than {MAX_MATH_NESTING} levels deep"),
                });
            }
            return None;
        }
        self.depth += 1;
        let atom = self.parse_single_atom_inner(stop);
        self.depth -= 1;
        atom
    }

    fn parse_single_atom_inner(&mut self, stop: SeqStop<'_>) -> Option<MathNode> {
        self.skip_ws();
        let start_pos = self.pos;
        let ch = self.peek()?;
        match ch {
            '{' => {
                self.bump();
                Some(self.parse_seq(SeqStop::Brace))
            }
            '~' => {
                self.bump();
                Some(MathNode::Space(333))
            }
            '\\' => {
                let rest = self.rest();
                if rest.starts_with("\\\\") {
                    // Top-level row separator inside stray expression.
                    self.pos += 2;
                    return Some(MathNode::Space(500));
                }
                self.bump();
                let cmd = self.read_command_name();
                match cmd {
                    "frac" | "dfrac" | "tfrac" | "cfrac" => {
                        let num = self.parse_group_or_atom();
                        let den = self.parse_group_or_atom();
                        Some(MathNode::Frac {
                            num: Box::new(num),
                            den: Box::new(den),
                            has_bar: true,
                        })
                    }
                    "binom" | "dbinom" | "tbinom" => {
                        let num = self.parse_group_or_atom();
                        let den = self.parse_group_or_atom();
                        Some(MathNode::Delimited {
                            left: DelimKind::ParenLeft,
                            right: DelimKind::ParenRight,
                            body: Box::new(MathNode::Frac {
                                num: Box::new(num),
                                den: Box::new(den),
                                has_bar: false,
                            }),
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
                    "overset" | "stackrel" => {
                        let over = self.parse_group_or_atom();
                        let base = self.parse_group_or_atom();
                        Some(MathNode::OverUnder {
                            base: Box::new(base),
                            over: Some(Box::new(over)),
                            under: None,
                        })
                    }
                    "underset" => {
                        let under = self.parse_group_or_atom();
                        let base = self.parse_group_or_atom();
                        Some(MathNode::OverUnder {
                            base: Box::new(base),
                            over: None,
                            under: Some(Box::new(under)),
                        })
                    }
                    "text" | "textrm" | "textnormal" | "textsf" | "mbox" | "hbox" => {
                        let raw = self.parse_raw_braced_text();
                        Some(parse_text_in_math(&raw))
                    }
                    "textbf" | "textit" | "texttt" => {
                        let raw = self.parse_raw_braced_text();
                        let style = match cmd {
                            "textbf" => MathFontStyle::Bold,
                            "textit" => MathFontStyle::Italic,
                            _ => MathFontStyle::Text,
                        };
                        Some(MathNode::StyledText {
                            style,
                            text: clean_text_escapes(&raw),
                        })
                    }
                    "ensuremath" | "mathop" | "mathbin" | "mathrel" | "mathord" | "mathopen"
                    | "mathclose" | "mathinner" | "smash" => Some(self.parse_group_or_atom()),
                    "mathstrut" | "strut" | "relax" | "protect" | "hline" | "xspace"
                    | "allowbreak" | "displaylimits" => Some(MathNode::Text(String::new())),
                    "color" => {
                        let _ = self.parse_raw_braced_text();
                        Some(MathNode::Text(String::new()))
                    }
                    "xrightarrow" | "xleftarrow" => {
                        let arrow = if cmd == "xrightarrow" { "⟶" } else { "⟵" };
                        let under = self.parse_bracket_opt().map(Box::new);
                        let over = self.parse_group_or_atom();
                        Some(MathNode::OverUnder {
                            base: Box::new(MathNode::Op(arrow.to_owned())),
                            over: Some(Box::new(over)),
                            under,
                        })
                    }
                    "pmod" => {
                        let modulus = self.parse_group_or_atom();
                        Some(MathNode::Seq(vec![
                            MathNode::Space(444),
                            MathNode::Text("(".to_owned()),
                            MathNode::StyledText {
                                style: MathFontStyle::Roman,
                                text: "mod".to_owned(),
                            },
                            MathNode::Space(333),
                            modulus,
                            MathNode::Text(")".to_owned()),
                        ]))
                    }
                    "substack" => {
                        let raw = self.parse_raw_braced_text();
                        Some(parse_math(&raw))
                    }
                    "middle" => Some(self.parse_delim_token().map_or_else(
                        || MathNode::Text(String::new()),
                        |kind| MathNode::SizedDelim {
                            kind,
                            scale_milli: 1200,
                        },
                    )),
                    "not" => match self.parse_group_or_atom() {
                        MathNode::Op(symbol) => {
                            let negated = match symbol.as_str() {
                                "=" => "≠".to_owned(),
                                "∈" => "∉".to_owned(),
                                "≡" => "≢".to_owned(),
                                "∣" => "∤".to_owned(),
                                "⊂" => "⊄".to_owned(),
                                "⊆" => "⊈".to_owned(),
                                other => format!("{other}\u{0338}"),
                            };
                            Some(MathNode::Op(negated))
                        }
                        other => Some(other),
                    },
                    "mathrm" | "mathsf" | "mathtt" | "mathnormal" => {
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Roman,
                            inner: Box::new(inner),
                        })
                    }
                    "mathbf" | "boldsymbol" | "bm" => {
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Bold,
                            inner: Box::new(inner),
                        })
                    }
                    "mathit" => {
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Italic,
                            inner: Box::new(inner),
                        })
                    }
                    "mathcal" | "mathscr" => {
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Calligraphic,
                            inner: Box::new(inner),
                        })
                    }
                    "mathfrak" => {
                        // The built-in fonts have no Fraktur, so the letters stay upright.
                        self.diagnostics.push(MathDiagnostic {
                            offset: start_pos,
                            code: DiagnosticCode::Unsupported,
                            message: "`\\mathfrak` letters are drawn in the regular font"
                                .to_owned(),
                        });
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Roman,
                            inner: Box::new(inner),
                        })
                    }
                    "mathbb" => {
                        let inner = self.parse_group_or_atom();
                        Some(MathNode::Styled {
                            style: MathFontStyle::Blackboard,
                            inner: Box::new(inner),
                        })
                    }
                    "operatorname" => {
                        let is_limits = self.consume_star();
                        let raw = clean_text_escapes(&self.parse_raw_braced_text());
                        if is_limits {
                            Some(MathNode::BigOp {
                                symbol: raw,
                                is_text_op: true,
                                default_limits: true,
                                limits_override: None,
                                sub: None,
                                sup: None,
                            })
                        } else {
                            Some(MathNode::StyledText {
                                style: MathFontStyle::Roman,
                                text: raw,
                            })
                        }
                    }
                    "arg" => {
                        if let Some(next_cmd @ ("min" | "max")) = self.peek_command_name() {
                            self.skip_ws();
                            self.bump();
                            let _ = self.read_command_name();
                            let symbol = if next_cmd == "min" {
                                "arg min"
                            } else {
                                "arg max"
                            };
                            Some(MathNode::BigOp {
                                symbol: symbol.to_owned(),
                                is_text_op: true,
                                default_limits: true,
                                limits_override: None,
                                sub: None,
                                sup: None,
                            })
                        } else {
                            Some(MathNode::StyledText {
                                style: MathFontStyle::Roman,
                                text: "arg".to_owned(),
                            })
                        }
                    }
                    "displaystyle" => Some(MathNode::DisplayStyle(true)),
                    "textstyle" | "scriptstyle" | "scriptscriptstyle" => {
                        Some(MathNode::DisplayStyle(false))
                    }
                    "label" => {
                        let _ = self.parse_raw_braced_text();
                        Some(MathNode::Text(String::new()))
                    }
                    "tag" => {
                        let _ = self.parse_raw_braced_text();
                        self.diagnostics.push(MathDiagnostic {
                            offset: start_pos,
                            code: DiagnosticCode::Unsupported,
                            message:
                                "`\\tag` is not supported; the equation keeps its automatic number"
                                    .to_owned(),
                        });
                        Some(MathNode::Text(String::new()))
                    }
                    "notag" | "nonumber" => Some(MathNode::Text(String::new())),
                    "hspace" => {
                        let _ = self.parse_raw_braced_text();
                        Some(MathNode::Space(500))
                    }
                    "left" => {
                        let left_delim = if let Some(d) = self.parse_delim_token() {
                            d
                        } else {
                            self.diagnostics.push(MathDiagnostic {
                                offset: start_pos,
                                code: DiagnosticCode::SyntaxError,
                                message: "expected delimiter after `\\left`".to_owned(),
                            });
                            DelimKind::None
                        };
                        let (body, reason) = self.parse_seq_inner(SeqStop::RightDelim, false);
                        let right_delim = if reason == StopReason::RightDelim {
                            if let Some(d) = self.parse_delim_token() {
                                d
                            } else {
                                self.diagnostics.push(MathDiagnostic {
                                    offset: self.pos,
                                    code: DiagnosticCode::SyntaxError,
                                    message: "expected delimiter after `\\right`".to_owned(),
                                });
                                DelimKind::None
                            }
                        } else {
                            self.diagnostics.push(MathDiagnostic {
                                offset: start_pos,
                                code: DiagnosticCode::SyntaxError,
                                message:
                                    "mismatched `\\left` delimiter: missing matching `\\right`"
                                        .to_owned(),
                            });
                            DelimKind::None
                        };
                        Some(MathNode::Delimited {
                            left: left_delim,
                            right: right_delim,
                            body: Box::new(body),
                        })
                    }
                    "right" => {
                        self.diagnostics.push(MathDiagnostic {
                            offset: start_pos,
                            code: DiagnosticCode::SyntaxError,
                            message: "mismatched `\\right` delimiter without matching `\\left`"
                                .to_owned(),
                        });
                        if let Some(d) = self.parse_delim_token() {
                            if d == DelimKind::None {
                                Some(MathNode::Text(String::new()))
                            } else {
                                Some(MathNode::SizedDelim {
                                    kind: d,
                                    scale_milli: 1000,
                                })
                            }
                        } else {
                            Some(MathNode::Text(String::new()))
                        }
                    }
                    "begin" => {
                        let env_name = self.parse_raw_braced_text();
                        let env_trim = env_name.trim();
                        if env_trim == "array" {
                            // Consume optional `[pos]` and mandatory `{col_spec}` of `array`.
                            self.skip_ws();
                            if self.peek() == Some('[') {
                                let _ = self.parse_bracket_opt();
                            }
                            let _ = self.parse_raw_braced_text();
                        }
                        Some(self.parse_math_environment(start_pos, env_trim))
                    }
                    "end" => {
                        // Stray `\end{...}` inside math.
                        let end_name = self.parse_raw_braced_text();
                        if !matches!(stop, SeqStop::EnvEnd(_)) {
                            self.diagnostics.push(MathDiagnostic {
                                offset: start_pos,
                                code: DiagnosticCode::UnclosedEnvironment,
                                message: format!(
                                    "unexpected `\\end{{{}}}` in math",
                                    end_name.trim()
                                ),
                            });
                        }
                        Some(MathNode::Text(String::new()))
                    }
                    other => {
                        if let Some(scale_milli) = delim_scale_milli_for_cmd(other) {
                            if let Some(d) = self.parse_delim_token() {
                                return Some(MathNode::SizedDelim {
                                    kind: d,
                                    scale_milli,
                                });
                            }
                            return Some(MathNode::Text(String::new()));
                        }
                        if let Some(milli_em) = space_milli_em_for_cmd(other) {
                            return Some(MathNode::Space(milli_em));
                        }
                        if let Some(kind) = accent_kind_for_cmd(other) {
                            let base = self.parse_group_or_atom();
                            return Some(MathNode::Accent {
                                kind,
                                base: Box::new(base),
                                sub: None,
                                sup: None,
                            });
                        }
                        if let Some((sym, is_text_op, default_limits)) = big_op_spec(other) {
                            return Some(MathNode::BigOp {
                                symbol: sym.to_owned(),
                                is_text_op,
                                default_limits,
                                limits_override: None,
                                sub: None,
                                sup: None,
                            });
                        }
                        if let Some(word) = upright_word_op(other) {
                            return Some(MathNode::StyledText {
                                style: MathFontStyle::Roman,
                                text: word.to_owned(),
                            });
                        }
                        if let Some(uni) = math_symbol_unicode(other) {
                            if is_relation_or_binop(uni) {
                                return Some(MathNode::Op(uni.to_owned()));
                            }
                            return Some(MathNode::Text(uni.to_owned()));
                        }
                        // Fallback: render unrecognized math command verbatim as text.
                        self.diagnostics.push(MathDiagnostic {
                            offset: start_pos,
                            code: DiagnosticCode::UnknownCommand,
                            message: format!("unknown math command `\\{other}`"),
                        });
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

    fn parse_math_environment(&mut self, begin_offset: usize, env_name: &str) -> MathNode {
        let mut rows: Vec<Vec<MathCell>> = Vec::new();
        let mut current_row: Vec<MathCell> = Vec::new();
        let mut closed_cleanly = false;

        loop {
            self.skip_ws();
            let cell_offset = self.pos;
            let (cell_node, reason) = self.parse_seq_inner(SeqStop::EnvEnd(env_name), true);

            // Avoid pushing a trailing empty cell/row after a final `\\`.
            let is_empty_cell = matches!(&cell_node, MathNode::Seq(v) if v.is_empty())
                || matches!(&cell_node, MathNode::Text(t) if t.is_empty());

            match reason {
                StopReason::CellSep => {
                    current_row.push(MathCell {
                        offset: cell_offset,
                        node: cell_node,
                    });
                    self.bump(); // consume `&`
                }
                StopReason::RowSep => {
                    if !is_empty_cell || !current_row.is_empty() {
                        current_row.push(MathCell {
                            offset: cell_offset,
                            node: cell_node,
                        });
                    }
                    if !current_row.is_empty() {
                        rows.push(std::mem::take(&mut current_row));
                    }
                    // Consume `\\` and optional `[dim]`.
                    if self.rest().starts_with("\\\\") {
                        self.pos += 2;
                        let _ = self.parse_bracket_opt();
                    }
                }
                StopReason::Matched => {
                    if !is_empty_cell || !current_row.is_empty() {
                        current_row.push(MathCell {
                            offset: cell_offset,
                            node: cell_node,
                        });
                    }
                    if !current_row.is_empty() {
                        rows.push(std::mem::take(&mut current_row));
                    }
                    closed_cleanly = true;
                    break;
                }
                StopReason::Eof | StopReason::OuterBoundary | StopReason::RightDelim => {
                    if !is_empty_cell || !current_row.is_empty() {
                        current_row.push(MathCell {
                            offset: cell_offset,
                            node: cell_node,
                        });
                    }
                    if !current_row.is_empty() {
                        rows.push(std::mem::take(&mut current_row));
                    }
                    break;
                }
            }
        }

        if !closed_cleanly {
            self.diagnostics.push(MathDiagnostic {
                offset: begin_offset,
                code: DiagnosticCode::UnclosedEnvironment,
                message: format!("unclosed math environment `{env_name}`"),
            });
        }

        if let Some(kind) = MatrixKind::from_env_name(env_name) {
            MathNode::Matrix { kind, rows }
        } else {
            if !matches!(
                env_name,
                "aligned"
                    | "gathered"
                    | "split"
                    | "equation"
                    | "equation*"
                    | "align"
                    | "align*"
                    | "gather"
                    | "gather*"
                    | "eqnarray"
                    | "eqnarray*"
                    | "flalign"
                    | "flalign*"
                    | "alignat"
                    | "alignat*"
                    | "multline"
                    | "multline*"
                    | "subarray"
            ) {
                self.diagnostics.push(MathDiagnostic {
                    offset: begin_offset,
                    code: DiagnosticCode::Unsupported,
                    message: format!(
                        "math environment `{env_name}` is not supported; its rows are laid out without special delimiters"
                    ),
                });
            }
            MathNode::AlignRows(rows)
        }
    }
}

fn match_env_tag<'a>(rest: &'a str, kw: &str) -> Option<(&'a str, usize)> {
    let after = rest.strip_prefix(kw)?;
    if after
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'*')
    {
        return None;
    }
    let ws = after.len() - after.trim_start_matches([' ', '\t']).len();
    let brace = after.get(ws..)?;
    if !brace.starts_with('{') {
        return None;
    }
    let close = brace[1..].find('}')?;
    let name = brace[1..1 + close].trim();
    if name.is_empty() || name.contains('\n') || name.contains('\\') {
        return None;
    }
    Some((name, kw.len() + ws + 1 + close + 1))
}

fn parse_text_in_math(raw: &str) -> MathNode {
    if !raw.contains('$') {
        return MathNode::StyledText {
            style: MathFontStyle::Text,
            text: clean_text_escapes(raw),
        };
    }
    let mut parts = Vec::new();
    let mut rem = raw;
    while let Some(dollar_pos) = rem.find('$') {
        let before = &rem[..dollar_pos];
        if !before.is_empty() {
            parts.push(MathNode::StyledText {
                style: MathFontStyle::Text,
                text: clean_text_escapes(before),
            });
        }
        let after_open = &rem[dollar_pos + 1..];
        if let Some(close_pos) = after_open.find('$') {
            parts.push(parse_math(&after_open[..close_pos]));
            rem = &after_open[close_pos + 1..];
        } else {
            parts.push(parse_math(after_open));
            rem = "";
            break;
        }
    }
    if !rem.is_empty() {
        parts.push(MathNode::StyledText {
            style: MathFontStyle::Text,
            text: clean_text_escapes(rem),
        });
    }
    if parts.len() == 1 {
        parts.pop().unwrap_or_else(|| MathNode::Text(String::new()))
    } else {
        MathNode::Seq(parts)
    }
}

fn clean_text_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && matches!(
                next,
                '{' | '}' | '$' | '%' | '&' | '#' | '_' | ' ' | ',' | ';' | ':' | '!'
            )
        {
            match next {
                ',' | ';' | ':' => out.push('\u{2009}'),
                '!' => {}
                _ => out.push(next),
            }
            chars.next();
            continue;
        }
        if ch == '~' {
            out.push('\u{00A0}');
        } else if ch == '\n' || ch == '\r' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Lays out a parsed [`MathNode`] relative to baseline `(0, 0)`, tagging every emitted
/// [`SceneItem`] with `StructTag::Formula { alt_latex }` and exact cell/line `SpanId`s.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_math_node(
    node: &MathNode,
    fonts: &MathFontData<'_>,
    font_size_pt: f32,
    color: Color,
    spans: SpanResolver<'_>,
    alt_latex: &str,
    display_mode: bool,
    occ: &mut u32,
) -> LaidOutMath {
    let mut ctx = MathLayoutCtx {
        fonts,
        color,
        spans,
        current_span: spans.default_span,
        alt_latex,
        occ,
    };
    ctx.layout(node, font_size_pt, display_mode, MathFontStyle::Normal)
}

struct MathLayoutCtx<'a> {
    fonts: &'a MathFontData<'a>,
    color: Color,
    spans: SpanResolver<'a>,
    current_span: SpanId,
    alt_latex: &'a str,
    occ: &'a mut u32,
}

impl MathLayoutCtx<'_> {
    fn next_item_id(&mut self) -> ItemId {
        let id = ItemId::from_span(self.current_span, *self.occ);
        *self.occ = self.occ.saturating_add(1);
        id
    }

    fn tag(&self) -> StructTag {
        StructTag::Formula {
            alt_latex: self.alt_latex.to_owned(),
        }
    }

    fn layout(
        &mut self,
        node: &MathNode,
        size: f32,
        display: bool,
        style: MathFontStyle,
    ) -> LaidOutMath {
        let size = size.max(4.0);
        match node {
            MathNode::Text(text) => self.layout_styled_str(text, size, style, false),
            MathNode::StyledText { style: st, text } => {
                self.layout_styled_str(text, size, *st, true)
            }
            MathNode::Styled { style: st, inner } => self.layout(inner, size, display, *st),
            MathNode::DisplayStyle(_) => LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: f64::from(size) * 0.72,
                descent: f64::from(size) * 0.20,
                visual_top: -(f64::from(size) * 0.72),
            },
            MathNode::Space(milli_em) => LaidOutMath {
                items: Vec::new(),
                width: canonical_f64(f64::from(size) * (f64::from(*milli_em) / 1000.0)),
                ascent: 0.0,
                descent: 0.0,
                visual_top: 0.0,
            },
            MathNode::Op(op) => {
                let pad = f64::from(size) * 0.22;
                let mut inner = self.layout_styled_str(op, size, MathFontStyle::Roman, false);
                shift_items(&mut inner.items, pad, 0.0);
                inner.width = canonical_f64(inner.width + 2.0 * pad);
                inner
            }
            MathNode::Seq(children) => {
                let mut items = Vec::new();
                let mut x = 0.0f64;
                let mut ascent = f64::from(size) * 0.72;
                let mut descent = f64::from(size) * 0.22;
                let mut visual_top = 0.0f64;
                let mut active_display = display;
                for child in children {
                    if let MathNode::DisplayStyle(d) = child {
                        active_display = *d;
                        continue;
                    }
                    let mut laid = self.layout(child, size, active_display, style);
                    shift_items(&mut laid.items, x, 0.0);
                    x += laid.width;
                    ascent = ascent.max(laid.ascent);
                    descent = descent.max(laid.descent);
                    visual_top = visual_top.min(laid.visual_top);
                    items.extend(laid.items);
                }
                LaidOutMath {
                    items,
                    width: canonical_f64(x.max(0.0)),
                    ascent,
                    descent,
                    visual_top,
                }
            }
            MathNode::BigOp {
                symbol,
                is_text_op,
                default_limits,
                limits_override,
                sub,
                sup,
            } => {
                let op_size = if *is_text_op {
                    size
                } else if display {
                    size * 1.45
                } else {
                    size * 1.15
                };
                let mut op = self.layout_big_op_symbol(symbol, op_size, *is_text_op);
                let mut items = Vec::new();
                let script_size = (size * 0.65).max(5.0);
                let stack_limits = limits_override.unwrap_or(display && *default_limits);

                if stack_limits {
                    let sup_laid = sup
                        .as_ref()
                        .map(|n| self.layout(n, script_size, false, style));
                    let sub_laid = sub
                        .as_ref()
                        .map(|n| self.layout(n, script_size, false, style));
                    let max_w = op
                        .width
                        .max(sup_laid.as_ref().map_or(0.0, |l| l.width))
                        .max(sub_laid.as_ref().map_or(0.0, |l| l.width));

                    let op_x = (max_w - op.width) * 0.5;
                    shift_items(&mut op.items, op_x, 0.0);
                    items.extend(op.items);
                    let mut ascent = op.ascent;
                    let mut descent = op.descent;
                    let mut visual_top = op.visual_top;

                    if let Some(mut s) = sup_laid {
                        let sx = (max_w - s.width) * 0.5;
                        let sy = -(op.ascent + s.descent + 1.5);
                        shift_items(&mut s.items, sx, sy);
                        ascent = ascent.max(op.ascent + s.total_height() + 1.5);
                        visual_top = visual_top.min(sy - s.ascent);
                        items.extend(s.items);
                    }
                    if let Some(mut s) = sub_laid {
                        let sx = (max_w - s.width) * 0.5;
                        let sy = op.descent + s.ascent + 1.5;
                        shift_items(&mut s.items, sx, sy);
                        descent = descent.max(op.descent + s.total_height() + 1.5);
                        items.extend(s.items);
                    }
                    let pad_right = f64::from(size) * 0.16;
                    LaidOutMath {
                        items,
                        width: canonical_f64(max_w + pad_right),
                        ascent,
                        descent,
                        visual_top,
                    }
                } else {
                    items.extend(op.items);
                    let mut max_script_w = 0.0f64;
                    let mut ascent = op.ascent;
                    let mut descent = op.descent;
                    let mut visual_top = op.visual_top;
                    let x_off = op.width + 1.0;
                    if let Some(n) = sup {
                        let mut s = self.layout(n, script_size, false, style);
                        let dy = -(f64::from(op_size) * 0.36);
                        shift_items(&mut s.items, x_off, dy);
                        max_script_w = max_script_w.max(s.width);
                        ascent = ascent.max(s.ascent - dy);
                        visual_top = visual_top.min(dy - s.ascent);
                        items.extend(s.items);
                    }
                    if let Some(n) = sub {
                        let mut s = self.layout(n, script_size, false, style);
                        let dy = f64::from(op_size) * 0.24;
                        shift_items(&mut s.items, x_off, dy);
                        max_script_w = max_script_w.max(s.width);
                        descent = descent.max(s.descent + dy);
                        items.extend(s.items);
                    }
                    let pad_right = f64::from(size) * 0.16;
                    LaidOutMath {
                        items,
                        width: canonical_f64(x_off + max_script_w + pad_right),
                        ascent,
                        descent,
                        visual_top,
                    }
                }
            }
            MathNode::Script { base, sub, sup } => {
                let b = self.layout(base, size, display, style);
                let script_size = (size * 0.70).max(5.0);
                let mut items = b.items;
                let mut max_script_w = 0.0f64;
                let mut ascent = b.ascent;
                let mut descent = b.descent;
                let mut visual_top = b.visual_top;
                let x_off = b.width + 0.5;

                if let Some(n) = sup {
                    let mut s = self.layout(n, script_size, false, style);
                    let shift_y = -(b.ascent.max(f64::from(size) * 0.70) * 0.52);
                    shift_items(&mut s.items, x_off, shift_y);
                    max_script_w = max_script_w.max(s.width);
                    ascent = ascent.max(s.ascent - shift_y);
                    visual_top = visual_top.min(shift_y - s.ascent);
                    items.extend(s.items);
                }
                if let Some(n) = sub {
                    let mut s = self.layout(n, script_size, false, style);
                    let shift_y = f64::from(size) * 0.22;
                    shift_items(&mut s.items, x_off, shift_y);
                    max_script_w = max_script_w.max(s.width);
                    descent = descent.max(s.descent + shift_y);
                    items.extend(s.items);
                }

                LaidOutMath {
                    items,
                    width: canonical_f64(x_off + max_script_w + 0.5),
                    ascent,
                    descent,
                    visual_top,
                }
            }
            MathNode::Frac { num, den, has_bar } => {
                let inner_size = if display {
                    size * 0.92
                } else {
                    (size * 0.72).max(5.5)
                };
                let mut n = self.layout(num, inner_size, false, style);
                let mut d = self.layout(den, inner_size, false, style);

                let pad = 2.5f64;
                let width = n.width.max(d.width) + 2.0 * pad;
                let axis_y = -(f64::from(size) * 0.25);
                let gap = if *has_bar { 2.0f64 } else { 2.5f64 };
                let rule_h = (f64::from(size) * 0.055).max(0.5);

                let num_y = axis_y - gap - n.descent;
                let den_y = axis_y + gap + d.ascent;
                shift_items(&mut n.items, (width - n.width) * 0.5, num_y);
                shift_items(&mut d.items, (width - d.width) * 0.5, den_y);

                let mut items = Vec::with_capacity(n.items.len() + d.items.len() + 1);
                items.extend(n.items);
                items.extend(d.items);

                if *has_bar && let Ok(stroke) = StrokeStyle::solid(self.color, rule_h) {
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
                        span: self.current_span,
                        struct_tag: Some(self.tag()),
                        kind: SceneKind::Path(path),
                    });
                }

                let ascent = (n.ascent - num_y).max(f64::from(size) * 0.72);
                let descent = (d.descent + den_y).max(f64::from(size) * 0.22);

                LaidOutMath {
                    items,
                    width: canonical_f64(width),
                    ascent,
                    descent,
                    visual_top: -ascent,
                }
            }
            MathNode::Sqrt { index, radicand } => {
                let mut rad = self.layout(radicand, size, display, style);
                let stroke_w = (f64::from(size) * 0.055).max(0.5);
                let mut x_off = 0.0f64;
                let mut items = Vec::new();
                let mut extra_ascent = 0.0f64;

                if let Some(idx_node) = index {
                    let mut idx = self.layout(idx_node, (size * 0.55).max(4.5), false, style);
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
                    let path = PathItem {
                        commands: vec![
                            PathCmd::MoveTo(Point { x: x_off, y: mid_y }),
                            PathCmd::LineTo(Point {
                                x: x_off + hook_w * 0.35,
                                y: bot_y,
                            }),
                            PathCmd::LineTo(Point {
                                x: x_off + hook_w,
                                y: top_y,
                            }),
                            PathCmd::LineTo(Point {
                                x: right_x,
                                y: top_y,
                            }),
                        ],
                        fill: None,
                        stroke: Some(stroke),
                    };
                    let bbox = stroked_path_bbox(&path, stroke_w);
                    items.push(SceneItem {
                        id: self.next_item_id(),
                        bbox,
                        span: self.current_span,
                        struct_tag: Some(self.tag()),
                        kind: SceneKind::Path(path),
                    });
                }

                let ascent = (rad.ascent + 3.0).max(extra_ascent);
                LaidOutMath {
                    items,
                    width: canonical_f64(right_x + 1.0),
                    ascent,
                    descent: rad.descent.max(bot_y),
                    visual_top: -ascent,
                }
            }
            MathNode::Delimited { left, right, body } => {
                let mut inner = self.layout(body, size, display, style);
                let axis_y = -(f64::from(size) * 0.25);
                let above_axis = (inner.ascent + axis_y).max(0.0);
                let below_axis = (inner.descent - axis_y).max(0.0);
                let mut half_h = above_axis.max(below_axis).max(f64::from(size) * 0.50);
                if half_h > f64::from(size) * 0.65 {
                    half_h += f64::from(size) * 0.08;
                }
                let top_y = axis_y - half_h;
                let bot_y = axis_y + half_h;

                let mut l_box = self.render_stretchy_delim(*left, size, top_y, bot_y);
                let mut r_box = self.render_stretchy_delim(*right, size, top_y, bot_y);

                let mut items = Vec::new();
                let l_w = l_box.width;
                items.append(&mut l_box.items);

                shift_items(&mut inner.items, l_w, 0.0);
                items.append(&mut inner.items);

                shift_items(&mut r_box.items, l_w + inner.width, 0.0);
                items.append(&mut r_box.items);

                let ascent = inner.ascent.max((-top_y).max(0.0)).max(l_box.ascent);
                let descent = inner.descent.max(bot_y.max(0.0)).max(l_box.descent);

                LaidOutMath {
                    items,
                    width: canonical_f64(l_w + inner.width + r_box.width),
                    ascent,
                    descent,
                    visual_top: -ascent,
                }
            }
            MathNode::SizedDelim { kind, scale_milli } => {
                let axis_y = -(f64::from(size) * 0.25);
                let half_h = f64::from(size) * (f64::from(*scale_milli) / 2000.0);
                let top_y = axis_y - half_h;
                let bot_y = axis_y + half_h;
                self.render_stretchy_delim(*kind, size, top_y, bot_y)
            }
            MathNode::Matrix { kind, rows } => self.layout_matrix(*kind, rows, size, style),
            MathNode::Accent {
                kind,
                base,
                sub,
                sup,
            } => self.layout_accent(
                *kind,
                base,
                sub.as_deref(),
                sup.as_deref(),
                size,
                display,
                style,
            ),
            MathNode::OverUnder { base, over, under } => {
                let mut b = self.layout(base, size, display, style);
                let script_size = (size * 0.68).max(5.0);
                let over_laid = over
                    .as_ref()
                    .map(|n| self.layout(n, script_size, false, style));
                let under_laid = under
                    .as_ref()
                    .map(|n| self.layout(n, script_size, false, style));

                let max_w = b
                    .width
                    .max(over_laid.as_ref().map_or(0.0, |l| l.width))
                    .max(under_laid.as_ref().map_or(0.0, |l| l.width));

                let mut items = Vec::new();
                shift_items(&mut b.items, (max_w - b.width) * 0.5, 0.0);
                items.extend(b.items);
                let mut ascent = b.ascent;
                let mut descent = b.descent;
                let mut visual_top = b.visual_top;

                if let Some(mut o) = over_laid {
                    let oy = b.visual_top - o.descent - 1.5;
                    shift_items(&mut o.items, (max_w - o.width) * 0.5, oy);
                    ascent = ascent.max(o.ascent - oy);
                    visual_top = visual_top.min(oy - o.ascent);
                    items.extend(o.items);
                }
                if let Some(mut u) = under_laid {
                    let uy = b.descent + u.ascent + 1.5;
                    shift_items(&mut u.items, (max_w - u.width) * 0.5, uy);
                    descent = descent.max(u.descent + uy);
                    items.extend(u.items);
                }

                LaidOutMath {
                    items,
                    width: canonical_f64(max_w),
                    ascent,
                    descent,
                    visual_top,
                }
            }
            MathNode::AlignRows(rows) => self.layout_align_rows(rows, size, display, style),
        }
    }

    fn layout_matrix(
        &mut self,
        kind: MatrixKind,
        rows: &[Vec<MathCell>],
        size: f32,
        style: MathFontStyle,
    ) -> LaidOutMath {
        let is_small = kind == MatrixKind::Small;
        let cell_size = if is_small {
            (size * 0.72).max(4.5)
        } else {
            size
        };
        let col_gap = match kind {
            MatrixKind::Cases => f64::from(size) * 1.0,
            MatrixKind::Small => f64::from(size) * 0.45,
            _ => f64::from(size) * 0.85,
        };
        let row_gap = if is_small {
            f64::from(size) * 0.25
        } else {
            f64::from(size) * 0.42
        };

        let saved_span = self.current_span;
        let mut laid_rows: Vec<Vec<LaidOutMath>> = Vec::with_capacity(rows.len());
        let mut num_cols = 0usize;

        for row in rows {
            num_cols = num_cols.max(row.len());
            let mut laid_row = Vec::with_capacity(row.len());
            for cell in row {
                self.current_span = self.spans.resolve(cell.offset);
                laid_row.push(self.layout(&cell.node, cell_size, false, style));
            }
            laid_rows.push(laid_row);
        }
        self.current_span = saved_span;

        if laid_rows.is_empty() || num_cols == 0 {
            return LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: f64::from(size) * 0.72,
                descent: f64::from(size) * 0.22,
                visual_top: -(f64::from(size) * 0.72),
            };
        }

        let mut col_widths = vec![0.0f64; num_cols];
        let mut row_asc = vec![f64::from(cell_size) * 0.72; laid_rows.len()];
        let mut row_desc = vec![f64::from(cell_size) * 0.22; laid_rows.len()];

        for (r_idx, row) in laid_rows.iter().enumerate() {
            for (c_idx, cell) in row.iter().enumerate() {
                col_widths[c_idx] = col_widths[c_idx].max(cell.width);
                row_asc[r_idx] = row_asc[r_idx].max(cell.ascent);
                row_desc[r_idx] = row_desc[r_idx].max(cell.descent);
            }
        }

        let inner_w: f64 =
            col_widths.iter().sum::<f64>() + col_gap * (num_cols.saturating_sub(1) as f64);
        let total_h: f64 = row_asc.iter().sum::<f64>()
            + row_desc.iter().sum::<f64>()
            + row_gap * (laid_rows.len().saturating_sub(1) as f64);

        let axis_y = -(f64::from(size) * 0.25);
        let top_y = axis_y - total_h * 0.5;
        let bot_y = axis_y + total_h * 0.5;

        let (left_delim, right_delim) = kind.delimiters();
        let delim_pad = f64::from(size) * 0.08;
        let mut l_box =
            self.render_stretchy_delim(left_delim, size, top_y - delim_pad, bot_y + delim_pad);
        let mut r_box =
            self.render_stretchy_delim(right_delim, size, top_y - delim_pad, bot_y + delim_pad);

        let mut items = Vec::new();
        let body_x = l_box.width;
        items.append(&mut l_box.items);

        let mut cur_y = top_y;
        for (r_idx, row) in laid_rows.into_iter().enumerate() {
            let baseline_y = cur_y + row_asc[r_idx];
            let mut cur_x = body_x;
            for (c_idx, mut cell) in row.into_iter().enumerate() {
                let cw = col_widths[c_idx];
                let cell_x = if kind == MatrixKind::Cases {
                    cur_x
                } else {
                    cur_x + (cw - cell.width) * 0.5
                };
                shift_items(&mut cell.items, cell_x, baseline_y);
                items.extend(cell.items);
                cur_x += cw + col_gap;
            }
            cur_y += row_asc[r_idx] + row_desc[r_idx] + row_gap;
        }

        shift_items(&mut r_box.items, body_x + inner_w, 0.0);
        items.append(&mut r_box.items);

        let ascent = (-(top_y - delim_pad))
            .max(f64::from(size) * 0.72)
            .max(l_box.ascent);
        let descent = (bot_y + delim_pad)
            .max(f64::from(size) * 0.22)
            .max(l_box.descent);

        LaidOutMath {
            items,
            width: canonical_f64(body_x + inner_w + r_box.width),
            ascent,
            descent,
            visual_top: -ascent,
        }
    }

    fn layout_align_rows(
        &mut self,
        rows: &[Vec<MathCell>],
        size: f32,
        display: bool,
        style: MathFontStyle,
    ) -> LaidOutMath {
        let saved_span = self.current_span;
        let mut laid_rows: Vec<Vec<LaidOutMath>> = Vec::with_capacity(rows.len());
        let mut num_cols = 0usize;
        for row in rows {
            num_cols = num_cols.max(row.len());
            let mut r_cells = Vec::with_capacity(row.len());
            for cell in row {
                self.current_span = self.spans.resolve(cell.offset);
                r_cells.push(self.layout(&cell.node, size, display, style));
            }
            laid_rows.push(r_cells);
        }
        self.current_span = saved_span;

        if laid_rows.is_empty() || num_cols == 0 {
            return LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: f64::from(size) * 0.72,
                descent: f64::from(size) * 0.22,
                visual_top: -(f64::from(size) * 0.72),
            };
        }

        let mut col_widths = vec![0.0f64; num_cols];
        for row in &laid_rows {
            for (c_idx, cell) in row.iter().enumerate() {
                col_widths[c_idx] = col_widths[c_idx].max(cell.width);
            }
        }

        let mut col_x = Vec::with_capacity(num_cols);
        let mut cx = 0.0f64;
        for (c_idx, &cw) in col_widths.iter().enumerate() {
            col_x.push(cx);
            let gap = if c_idx + 1 < num_cols {
                if c_idx % 2 == 0 {
                    0.0
                } else {
                    f64::from(size) * 1.5
                }
            } else {
                0.0
            };
            cx += cw + gap;
        }
        let max_w = cx;

        let mut items = Vec::new();
        let mut y = 0.0f64;
        let row_gap = f64::from(size) * 0.55;
        let mut total_ascent = 0.0f64;
        let mut last_descent = 0.0f64;

        for (r_idx, row) in laid_rows.into_iter().enumerate() {
            let mut row_items = Vec::new();
            let mut row_asc = f64::from(size) * 0.72;
            let mut row_desc = f64::from(size) * 0.22;
            for (c_idx, mut c) in row.into_iter().enumerate() {
                let cw = col_widths[c_idx];
                let cell_x = if num_cols > 1 && c_idx % 2 == 0 {
                    col_x[c_idx] + (cw - c.width)
                } else {
                    col_x[c_idx]
                };
                shift_items(&mut c.items, cell_x, 0.0);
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
            y += row_desc;
        }

        LaidOutMath {
            items,
            width: canonical_f64(max_w),
            ascent: total_ascent,
            descent: (y - total_ascent).max(last_descent),
            visual_top: -total_ascent,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_accent(
        &mut self,
        kind: AccentKind,
        base: &MathNode,
        sub: Option<&MathNode>,
        sup: Option<&MathNode>,
        size: f32,
        display: bool,
        style: MathFontStyle,
    ) -> LaidOutMath {
        let mut b = self.layout(base, size, display, style);
        let w = b.width.max(f64::from(size) * 0.30);
        let stroke_w = (f64::from(size) * 0.055).max(0.55);
        let pad = (f64::from(size) * 0.12).max(1.0);
        let base_top = if b.visual_top < 0.0 {
            b.visual_top
        } else {
            -(b.ascent * 0.72)
        };
        let y_above = base_top - pad;
        let y_below = b.descent + pad;

        let mut items = Vec::new();
        let mut extra_items = Vec::new();
        let mut top_extent = -b.ascent;
        let mut bot_extent = b.descent;
        let cx = b.width * 0.5;

        match kind {
            AccentKind::Hat => {
                let aw = (w * 0.70).clamp(f64::from(size) * 0.35, f64::from(size) * 0.55);
                let ah = f64::from(size) * 0.18;
                let commands = vec![
                    PathCmd::MoveTo(Point {
                        x: cx - aw * 0.5,
                        y: y_above,
                    }),
                    PathCmd::LineTo(Point {
                        x: cx,
                        y: y_above - ah,
                    }),
                    PathCmd::LineTo(Point {
                        x: cx + aw * 0.5,
                        y: y_above,
                    }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y_above - ah - stroke_w);
            }
            AccentKind::WideHat => {
                let x0 = 0.5;
                let x1 = (b.width - 0.5).max(w - 0.5);
                let ah = (w * 0.14).clamp(f64::from(size) * 0.18, f64::from(size) * 0.34);
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x0, y: y_above }),
                    PathCmd::LineTo(Point {
                        x: (x0 + x1) * 0.5,
                        y: y_above - ah,
                    }),
                    PathCmd::LineTo(Point { x: x1, y: y_above }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y_above - ah - stroke_w);
            }
            AccentKind::Bar => {
                let bw = (w * 0.75).max(f64::from(size) * 0.38);
                let y = y_above - stroke_w * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point {
                        x: cx - bw * 0.5,
                        y,
                    }),
                    PathCmd::LineTo(Point {
                        x: cx + bw * 0.5,
                        y,
                    }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y - stroke_w);
            }
            AccentKind::Overline => {
                let y = y_above - stroke_w * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: 0.0, y }),
                    PathCmd::LineTo(Point {
                        x: b.width.max(w),
                        y,
                    }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y - stroke_w);
            }
            AccentKind::Underline => {
                let y = y_below + stroke_w * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: 0.0, y }),
                    PathCmd::LineTo(Point {
                        x: b.width.max(w),
                        y,
                    }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                bot_extent = bot_extent.max(y + stroke_w);
            }
            AccentKind::Tilde => {
                let tw = (w * 0.75).clamp(f64::from(size) * 0.38, f64::from(size) * 0.60);
                let th = f64::from(size) * 0.14;
                let x0 = cx - tw * 0.5;
                let x1 = cx + tw * 0.5;
                let y = y_above - th * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point {
                        x: x0,
                        y: y + th * 0.3,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: x0 + tw * 0.30,
                            y: y - th * 0.9,
                        },
                        ctrl2: Point {
                            x: x0 + tw * 0.70,
                            y: y + th * 0.9,
                        },
                        to: Point {
                            x: x1,
                            y: y - th * 0.3,
                        },
                    },
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y - th - stroke_w);
            }
            AccentKind::WideTilde => {
                let x0 = 0.5;
                let x1 = (b.width - 0.5).max(w - 0.5);
                let tw = x1 - x0;
                let th = (tw * 0.09).clamp(f64::from(size) * 0.14, f64::from(size) * 0.24);
                let y = y_above - th * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point {
                        x: x0,
                        y: y + th * 0.3,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: x0 + tw * 0.30,
                            y: y - th,
                        },
                        ctrl2: Point {
                            x: x0 + tw * 0.70,
                            y: y + th,
                        },
                        to: Point {
                            x: x1,
                            y: y - th * 0.3,
                        },
                    },
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y - th - stroke_w);
            }
            AccentKind::Vec => {
                let aw = (w * 0.80).clamp(f64::from(size) * 0.42, f64::from(size) * 0.65);
                let head = f64::from(size) * 0.14;
                let x0 = cx - aw * 0.5;
                let x1 = cx + aw * 0.5;
                let y = y_above - head;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x0, y }),
                    PathCmd::LineTo(Point { x: x1, y }),
                    PathCmd::MoveTo(Point {
                        x: x1 - head,
                        y: y - head * 0.75,
                    }),
                    PathCmd::LineTo(Point { x: x1, y }),
                    PathCmd::LineTo(Point {
                        x: x1 - head,
                        y: y + head * 0.75,
                    }),
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y - head - stroke_w);
            }
            AccentKind::Dot => {
                let r = (f64::from(size) * 0.065).max(0.6);
                let cy = y_above - r;
                self.push_filled_circle(&mut extra_items, cx, cy, r);
                top_extent = top_extent.min(cy - r);
            }
            AccentKind::Ddot => {
                let r = (f64::from(size) * 0.062).max(0.55);
                let cy = y_above - r;
                let dx = r * 1.85;
                self.push_filled_circle(&mut extra_items, cx - dx, cy, r);
                self.push_filled_circle(&mut extra_items, cx + dx, cy, r);
                top_extent = top_extent.min(cy - r);
            }
            AccentKind::Overbrace => {
                let bw = b.width.max(w);
                let bh = (f64::from(size) * 0.34).max(2.5);
                let y0 = y_above;
                let y_mid = y0 - bh;
                let y_arm = y0 - bh * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: 0.0, y: y0 }),
                    PathCmd::CubicTo {
                        ctrl1: Point { x: 0.0, y: y_arm },
                        ctrl2: Point {
                            x: bw * 0.14,
                            y: y_arm,
                        },
                        to: Point {
                            x: bw * 0.25,
                            y: y_arm,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: bw * 0.43,
                        y: y_arm,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.48,
                            y: y_arm,
                        },
                        ctrl2: Point {
                            x: bw * 0.50,
                            y: y_mid + bh * 0.15,
                        },
                        to: Point {
                            x: bw * 0.50,
                            y: y_mid,
                        },
                    },
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.50,
                            y: y_mid + bh * 0.15,
                        },
                        ctrl2: Point {
                            x: bw * 0.52,
                            y: y_arm,
                        },
                        to: Point {
                            x: bw * 0.57,
                            y: y_arm,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: bw * 0.75,
                        y: y_arm,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.86,
                            y: y_arm,
                        },
                        ctrl2: Point { x: bw, y: y_arm },
                        to: Point { x: bw, y: y0 },
                    },
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                top_extent = top_extent.min(y_mid - stroke_w);

                let script_size = (size * 0.68).max(5.0);
                let label_node = sup.or(sub);
                if let Some(lbl) = label_node {
                    let mut l = self.layout(lbl, script_size, false, style);
                    let total_w = bw.max(l.width);
                    let base_shift = (total_w - bw) * 0.5;
                    shift_items(&mut b.items, base_shift, 0.0);
                    shift_items(&mut extra_items, base_shift, 0.0);
                    let ly = y_mid - l.descent - 1.8;
                    shift_items(&mut l.items, (total_w - l.width) * 0.5, ly);
                    top_extent = top_extent.min(ly - l.ascent);
                    items.extend(b.items);
                    items.extend(extra_items);
                    items.extend(l.items);
                    let ascent = (-top_extent).max(b.ascent);
                    return LaidOutMath {
                        items,
                        width: canonical_f64(total_w),
                        ascent,
                        descent: bot_extent,
                        visual_top: top_extent,
                    };
                }
            }
            AccentKind::Underbrace => {
                let bw = b.width.max(w);
                let bh = (f64::from(size) * 0.34).max(2.5);
                let y0 = y_below;
                let y_mid = y0 + bh;
                let y_arm = y0 + bh * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: 0.0, y: y0 }),
                    PathCmd::CubicTo {
                        ctrl1: Point { x: 0.0, y: y_arm },
                        ctrl2: Point {
                            x: bw * 0.14,
                            y: y_arm,
                        },
                        to: Point {
                            x: bw * 0.25,
                            y: y_arm,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: bw * 0.43,
                        y: y_arm,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.48,
                            y: y_arm,
                        },
                        ctrl2: Point {
                            x: bw * 0.50,
                            y: y_mid - bh * 0.15,
                        },
                        to: Point {
                            x: bw * 0.50,
                            y: y_mid,
                        },
                    },
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.50,
                            y: y_mid - bh * 0.15,
                        },
                        ctrl2: Point {
                            x: bw * 0.52,
                            y: y_arm,
                        },
                        to: Point {
                            x: bw * 0.57,
                            y: y_arm,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: bw * 0.75,
                        y: y_arm,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: bw * 0.86,
                            y: y_arm,
                        },
                        ctrl2: Point { x: bw, y: y_arm },
                        to: Point { x: bw, y: y0 },
                    },
                ];
                self.push_stroked_path(&mut extra_items, commands, stroke_w);
                bot_extent = bot_extent.max(y_mid + stroke_w);

                let script_size = (size * 0.68).max(5.0);
                let label_node = sub.or(sup);
                if let Some(lbl) = label_node {
                    let mut l = self.layout(lbl, script_size, false, style);
                    let total_w = bw.max(l.width);
                    let base_shift = (total_w - bw) * 0.5;
                    shift_items(&mut b.items, base_shift, 0.0);
                    shift_items(&mut extra_items, base_shift, 0.0);
                    let ly = y_mid + l.ascent + 1.8;
                    shift_items(&mut l.items, (total_w - l.width) * 0.5, ly);
                    bot_extent = bot_extent.max(ly + l.descent);
                    items.extend(b.items);
                    items.extend(extra_items);
                    items.extend(l.items);
                    let ascent = (-top_extent).max(b.ascent);
                    return LaidOutMath {
                        items,
                        width: canonical_f64(total_w),
                        ascent,
                        descent: bot_extent,
                        visual_top: top_extent,
                    };
                }
            }
        }

        items.extend(b.items);
        items.extend(extra_items);
        let ascent = (-top_extent).max(b.ascent);
        LaidOutMath {
            items,
            width: canonical_f64(b.width),
            ascent,
            descent: bot_extent,
            visual_top: top_extent,
        }
    }

    fn push_stroked_path(
        &mut self,
        out: &mut Vec<SceneItem>,
        commands: Vec<PathCmd>,
        stroke_w: f64,
    ) {
        let Ok(mut stroke) = StrokeStyle::solid(self.color, stroke_w) else {
            return;
        };
        stroke.line_cap = LineCap::Round;
        stroke.line_join = LineJoin::Round;
        let path = PathItem {
            commands,
            fill: None,
            stroke: Some(stroke),
        };
        let bbox = stroked_path_bbox(&path, stroke_w);
        out.push(SceneItem {
            id: self.next_item_id(),
            bbox,
            span: self.current_span,
            struct_tag: Some(self.tag()),
            kind: SceneKind::Path(path),
        });
    }

    fn push_filled_circle(&mut self, out: &mut Vec<SceneItem>, cx: f64, cy: f64, r: f64) {
        let k = 0.552_284_749_8 * r;
        let commands = vec![
            PathCmd::MoveTo(Point { x: cx + r, y: cy }),
            PathCmd::CubicTo {
                ctrl1: Point {
                    x: cx + r,
                    y: cy + k,
                },
                ctrl2: Point {
                    x: cx + k,
                    y: cy + r,
                },
                to: Point { x: cx, y: cy + r },
            },
            PathCmd::CubicTo {
                ctrl1: Point {
                    x: cx - k,
                    y: cy + r,
                },
                ctrl2: Point {
                    x: cx - r,
                    y: cy + k,
                },
                to: Point { x: cx - r, y: cy },
            },
            PathCmd::CubicTo {
                ctrl1: Point {
                    x: cx - r,
                    y: cy - k,
                },
                ctrl2: Point {
                    x: cx - k,
                    y: cy - r,
                },
                to: Point { x: cx, y: cy - r },
            },
            PathCmd::CubicTo {
                ctrl1: Point {
                    x: cx + k,
                    y: cy - r,
                },
                ctrl2: Point {
                    x: cx + r,
                    y: cy - k,
                },
                to: Point { x: cx + r, y: cy },
            },
            PathCmd::Close,
        ];
        let path = PathItem {
            commands,
            fill: Some(FillStyle {
                color: self.color,
                rule: FillRule::NonZero,
            }),
            stroke: None,
        };
        let bbox = Rect {
            x: canonical_f64(cx - r),
            y: canonical_f64(cy - r),
            width: canonical_f64(2.0 * r),
            height: canonical_f64(2.0 * r),
        };
        out.push(SceneItem {
            id: self.next_item_id(),
            bbox,
            span: self.current_span,
            struct_tag: Some(self.tag()),
            kind: SceneKind::Path(path),
        });
    }

    fn render_stretchy_delim(
        &mut self,
        kind: DelimKind,
        size: f32,
        top_y: f64,
        bot_y: f64,
    ) -> LaidOutMath {
        if kind == DelimKind::None {
            return LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: 0.0,
                descent: 0.0,
                visual_top: 0.0,
            };
        }

        let h = (bot_y - top_y).max(f64::from(size) * 0.8);
        let mid_y = (top_y + bot_y) * 0.5;
        let stroke_w = (f64::from(size) * 0.055 + h * 0.012).clamp(0.55, f64::from(size) * 0.11);
        let pad_x = (f64::from(size) * 0.09).max(0.7);

        let mut items = Vec::new();
        let width;

        match kind {
            DelimKind::None => unreachable!(),
            DelimKind::ParenLeft | DelimKind::ParenRight => {
                let cw = (f64::from(size) * 0.22 + h * 0.065).min(f64::from(size) * 0.58);
                width = cw + 2.0 * pad_x;
                let (x_end, x_ctrl) = if kind == DelimKind::ParenLeft {
                    (pad_x + cw, pad_x - cw * 0.15)
                } else {
                    (pad_x, pad_x + cw * 1.15)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x_end, y: top_y }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: x_ctrl,
                            y: top_y + h * 0.28,
                        },
                        ctrl2: Point {
                            x: x_ctrl,
                            y: bot_y - h * 0.28,
                        },
                        to: Point { x: x_end, y: bot_y },
                    },
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::BracketLeft | DelimKind::BracketRight => {
                let bw = (f64::from(size) * 0.22).max(2.0);
                width = bw + 2.0 * pad_x;
                let (x_stem, x_tip) = if kind == DelimKind::BracketLeft {
                    (pad_x, pad_x + bw)
                } else {
                    (pad_x + bw, pad_x)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x_tip, y: top_y }),
                    PathCmd::LineTo(Point {
                        x: x_stem,
                        y: top_y,
                    }),
                    PathCmd::LineTo(Point {
                        x: x_stem,
                        y: bot_y,
                    }),
                    PathCmd::LineTo(Point { x: x_tip, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::FloorLeft | DelimKind::FloorRight => {
                let bw = (f64::from(size) * 0.22).max(2.0);
                width = bw + 2.0 * pad_x;
                let (x_stem, x_tip) = if kind == DelimKind::FloorLeft {
                    (pad_x, pad_x + bw)
                } else {
                    (pad_x + bw, pad_x)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point {
                        x: x_stem,
                        y: top_y,
                    }),
                    PathCmd::LineTo(Point {
                        x: x_stem,
                        y: bot_y,
                    }),
                    PathCmd::LineTo(Point { x: x_tip, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::CeilLeft | DelimKind::CeilRight => {
                let bw = (f64::from(size) * 0.22).max(2.0);
                width = bw + 2.0 * pad_x;
                let (x_stem, x_tip) = if kind == DelimKind::CeilLeft {
                    (pad_x, pad_x + bw)
                } else {
                    (pad_x + bw, pad_x)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x_tip, y: top_y }),
                    PathCmd::LineTo(Point {
                        x: x_stem,
                        y: top_y,
                    }),
                    PathCmd::LineTo(Point {
                        x: x_stem,
                        y: bot_y,
                    }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::BraceLeft | DelimKind::BraceRight => {
                let bw = (f64::from(size) * 0.28 + h * 0.04).min(f64::from(size) * 0.56);
                width = bw + 2.0 * pad_x;
                let (x_end, x_mid, x_tip) = if kind == DelimKind::BraceLeft {
                    (pad_x + bw, pad_x + bw * 0.5, pad_x)
                } else {
                    (pad_x, pad_x + bw * 0.5, pad_x + bw)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x_end, y: top_y }),
                    PathCmd::CubicTo {
                        ctrl1: Point { x: x_mid, y: top_y },
                        ctrl2: Point {
                            x: x_mid,
                            y: top_y + h * 0.14,
                        },
                        to: Point {
                            x: x_mid,
                            y: top_y + h * 0.25,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: x_mid,
                        y: mid_y - h * 0.08,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: x_mid,
                            y: mid_y - h * 0.02,
                        },
                        ctrl2: Point {
                            x: (x_mid + x_tip) * 0.5,
                            y: mid_y,
                        },
                        to: Point { x: x_tip, y: mid_y },
                    },
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: (x_mid + x_tip) * 0.5,
                            y: mid_y,
                        },
                        ctrl2: Point {
                            x: x_mid,
                            y: mid_y + h * 0.02,
                        },
                        to: Point {
                            x: x_mid,
                            y: mid_y + h * 0.08,
                        },
                    },
                    PathCmd::LineTo(Point {
                        x: x_mid,
                        y: bot_y - h * 0.25,
                    }),
                    PathCmd::CubicTo {
                        ctrl1: Point {
                            x: x_mid,
                            y: bot_y - h * 0.14,
                        },
                        ctrl2: Point { x: x_mid, y: bot_y },
                        to: Point { x: x_end, y: bot_y },
                    },
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::Vert => {
                width = stroke_w + 2.0 * pad_x;
                let x = pad_x + stroke_w * 0.5;
                let commands = vec![
                    PathCmd::MoveTo(Point { x, y: top_y }),
                    PathCmd::LineTo(Point { x, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::DoubleVert => {
                let gap = (f64::from(size) * 0.16).max(1.4);
                width = 2.0 * stroke_w + gap + 2.0 * pad_x;
                let x1 = pad_x + stroke_w * 0.5;
                let x2 = x1 + stroke_w + gap;
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x1, y: top_y }),
                    PathCmd::LineTo(Point { x: x1, y: bot_y }),
                    PathCmd::MoveTo(Point { x: x2, y: top_y }),
                    PathCmd::LineTo(Point { x: x2, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::AngleLeft | DelimKind::AngleRight => {
                let aw = (f64::from(size) * 0.26 + h * 0.06).min(f64::from(size) * 0.55);
                width = aw + 2.0 * pad_x;
                let (x_end, x_tip) = if kind == DelimKind::AngleLeft {
                    (pad_x + aw, pad_x)
                } else {
                    (pad_x, pad_x + aw)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x_end, y: top_y }),
                    PathCmd::LineTo(Point { x: x_tip, y: mid_y }),
                    PathCmd::LineTo(Point { x: x_end, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
            DelimKind::Slash | DelimKind::Backslash => {
                let sw = (f64::from(size) * 0.26 + h * 0.08).min(f64::from(size) * 0.65);
                width = sw + 2.0 * pad_x;
                let (x0, x1) = if kind == DelimKind::Slash {
                    (pad_x + sw, pad_x)
                } else {
                    (pad_x, pad_x + sw)
                };
                let commands = vec![
                    PathCmd::MoveTo(Point { x: x0, y: top_y }),
                    PathCmd::LineTo(Point { x: x1, y: bot_y }),
                ];
                self.push_stroked_path(&mut items, commands, stroke_w);
            }
        }

        let ascent = (-top_y + stroke_w * 0.5).max(0.0);
        let descent = (bot_y + stroke_w * 0.5).max(0.0);
        LaidOutMath {
            items,
            width: canonical_f64(width),
            ascent,
            descent,
            visual_top: -ascent,
        }
    }

    fn layout_big_op_symbol(
        &mut self,
        symbol: &str,
        op_size: f32,
        is_text_op: bool,
    ) -> LaidOutMath {
        if is_text_op {
            return self.layout_styled_str(symbol, op_size, MathFontStyle::Roman, true);
        }

        if symbol == "∮" && !font_has_char(self.fonts.math_bytes, '∮') {
            let mut base = self.layout_glyph_run_with_unicode(
                self.fonts.ids.math,
                self.fonts.math_bytes,
                op_size,
                "∫",
                "∮",
            );
            let axis_y = -(f64::from(op_size) * 0.25);
            let r = (f64::from(op_size) * 0.16).max(1.5);
            let stroke_w = (f64::from(op_size) * 0.055).max(0.55);
            let cx = base.width * 0.52;
            let k = 0.552_284_749_8 * r;
            let commands = vec![
                PathCmd::MoveTo(Point {
                    x: cx + r,
                    y: axis_y,
                }),
                PathCmd::CubicTo {
                    ctrl1: Point {
                        x: cx + r,
                        y: axis_y + k,
                    },
                    ctrl2: Point {
                        x: cx + k,
                        y: axis_y + r,
                    },
                    to: Point {
                        x: cx,
                        y: axis_y + r,
                    },
                },
                PathCmd::CubicTo {
                    ctrl1: Point {
                        x: cx - k,
                        y: axis_y + r,
                    },
                    ctrl2: Point {
                        x: cx - r,
                        y: axis_y + k,
                    },
                    to: Point {
                        x: cx - r,
                        y: axis_y,
                    },
                },
                PathCmd::CubicTo {
                    ctrl1: Point {
                        x: cx - r,
                        y: axis_y - k,
                    },
                    ctrl2: Point {
                        x: cx - k,
                        y: axis_y - r,
                    },
                    to: Point {
                        x: cx,
                        y: axis_y - r,
                    },
                },
                PathCmd::CubicTo {
                    ctrl1: Point {
                        x: cx + k,
                        y: axis_y - r,
                    },
                    ctrl2: Point {
                        x: cx + r,
                        y: axis_y - k,
                    },
                    to: Point {
                        x: cx + r,
                        y: axis_y,
                    },
                },
                PathCmd::Close,
            ];
            self.push_stroked_path(&mut base.items, commands, stroke_w);
            return base;
        }

        if (symbol == "⋃" || symbol == "⋂")
            && symbol
                .chars()
                .next()
                .is_some_and(|ch| !font_has_char(self.fonts.math_bytes, ch))
        {
            let shape_ch = if symbol == "⋃" { "∪" } else { "∩" };
            return self.layout_glyph_run_with_unicode(
                self.fonts.ids.math,
                self.fonts.math_bytes,
                op_size * 1.15,
                shape_ch,
                symbol,
            );
        }

        self.layout_glyph_run(self.fonts.ids.math, self.fonts.math_bytes, op_size, symbol)
    }

    fn layout_styled_str(
        &mut self,
        text: &str,
        size: f32,
        style: MathFontStyle,
        preserve_spaces: bool,
    ) -> LaidOutMath {
        if text.is_empty() {
            return LaidOutMath {
                items: Vec::new(),
                width: 0.0,
                ascent: f64::from(size) * 0.72,
                descent: f64::from(size) * 0.20,
                visual_top: -(f64::from(size) * 0.72),
            };
        }

        if preserve_spaces || style == MathFontStyle::Text {
            return self.layout_glyph_run(
                self.fonts.ids.regular,
                self.fonts.regular_bytes,
                size,
                text,
            );
        }

        match style {
            MathFontStyle::Roman => {
                self.layout_glyph_run(self.fonts.ids.regular, self.fonts.regular_bytes, size, text)
            }
            MathFontStyle::Bold => {
                self.layout_glyph_run(self.fonts.ids.bold, self.fonts.bold_bytes, size, text)
            }
            MathFontStyle::Italic => {
                self.layout_glyph_run(self.fonts.ids.italic, self.fonts.italic_bytes, size, text)
            }
            MathFontStyle::Text => {
                self.layout_glyph_run(self.fonts.ids.regular, self.fonts.regular_bytes, size, text)
            }
            MathFontStyle::Blackboard => {
                let mut mapped = String::with_capacity(text.len() * 4);
                for ch in text.chars() {
                    mapped.push(to_blackboard_char(ch));
                }
                self.layout_glyph_run(self.fonts.ids.math, self.fonts.math_bytes, size, &mapped)
            }
            MathFontStyle::Calligraphic => {
                let mut all_in_math_font = true;
                let mut mapped = String::with_capacity(text.len() * 4);
                for ch in text.chars() {
                    let sc = to_calligraphic_char(ch);
                    if !font_has_char(self.fonts.math_bytes, sc) {
                        all_in_math_font = false;
                        break;
                    }
                    mapped.push(sc);
                }
                if all_in_math_font {
                    self.layout_glyph_run(self.fonts.ids.math, self.fonts.math_bytes, size, &mapped)
                } else {
                    self.layout_glyph_run(
                        self.fonts.ids.italic,
                        self.fonts.italic_bytes,
                        size,
                        text,
                    )
                }
            }
            MathFontStyle::Normal => {
                if text.chars().all(|c| c.is_ascii_alphabetic()) {
                    self.layout_glyph_run(
                        self.fonts.ids.italic,
                        self.fonts.italic_bytes,
                        size,
                        text,
                    )
                } else {
                    self.layout_glyph_run(self.fonts.ids.math, self.fonts.math_bytes, size, text)
                }
            }
        }
    }

    fn layout_glyph_run(
        &mut self,
        font_id: FontId,
        font_bytes: &[u8],
        size: f32,
        text: &str,
    ) -> LaidOutMath {
        if let Some(symbol) = single_char(text)
            && !symbol.is_ascii()
            && !font_has_char(font_bytes, symbol)
            && let Some(substitute) = self.layout_missing_symbol(symbol, size, text)
        {
            return substitute;
        }
        let shaped = shape_text_run(font_bytes, size, text);
        let width = f64::from(shaped.total_advance_pt).max(0.0);
        let (v_asc, v_desc) = text_visual_bounds(font_bytes, size, text);
        let ascent = v_asc.max(f64::from(size) * 0.72);
        let descent = v_desc.max(f64::from(size) * 0.22);
        let run = GlyphRun {
            font: font_id,
            font_size_pt: size,
            color: self.color,
            origin: Point { x: 0.0, y: 0.0 },
            glyphs: shaped.glyphs,
        };
        let bbox = Rect {
            x: 0.0,
            y: -ascent,
            width,
            height: ascent + descent,
        };
        let item = SceneItem {
            id: self.next_item_id(),
            bbox,
            span: self.current_span,
            struct_tag: Some(self.tag()),
            kind: SceneKind::GlyphRun(run),
        };
        LaidOutMath {
            items: vec![item],
            width: canonical_f64(width),
            ascent,
            descent,
            visual_top: -v_asc,
        }
    }

    /// Draws a symbol that the serif fonts lack from their other glyphs or from the mono font.
    fn layout_missing_symbol(
        &mut self,
        symbol: char,
        size: f32,
        text: &str,
    ) -> Option<LaidOutMath> {
        let (ids, math_bytes, mono_bytes) =
            (self.fonts.ids, self.fonts.math_bytes, self.fonts.mono_bytes);
        // Each shape after the first is moved by `(dx, dy)` em from where it would naturally go.
        let (shape, dx, dy): (&str, f32, f32) = match symbol {
            '≪' => ("<<", -0.36, 0.0),
            '≫' => (">>", -0.36, 0.0),
            '⋮' => ("...", -0.32, -0.3),
            '⋱' => ("...", -0.02, 0.3),
            '⋯' => ("···", 0.0, 0.0),
            '∖' => ("\\", 0.0, 0.0),
            'ℓ' => ("𝑙", 0.0, 0.0),
            'ℜ' => ("Re", 0.0, 0.0),
            'ℑ' => ("Im", 0.0, 0.0),
            '⩽' => ("≤", 0.0, 0.0),
            '⩾' => ("≥", 0.0, 0.0),
            _ => {
                let in_mono = match symbol {
                    '⪯' => '≼',
                    '⪰' => '≽',
                    other => other,
                };
                return font_has_char(mono_bytes, in_mono).then(|| {
                    let shape = in_mono.to_string();
                    self.layout_glyph_run_with_unicode(ids.mono, mono_bytes, size, &shape, text)
                });
            }
        };
        if !shape.chars().all(|c| font_has_char(math_bytes, c)) {
            return None;
        }
        let mut laid = self.layout_glyph_run_with_unicode(ids.math, math_bytes, size, shape, text);
        let mut removed = 0.0f32;
        for item in &mut laid.items {
            let SceneKind::GlyphRun(run) = &mut item.kind else {
                continue;
            };
            let last = run.glyphs.len().saturating_sub(1);
            for (index, glyph) in run.glyphs.iter_mut().enumerate() {
                if index < last {
                    glyph.x_advance += dx * size;
                    removed += dx * size;
                }
                // The three dots of `⋱` descend to the baseline, those of `⋮` rise from it.
                let step = if dy > 0.0 {
                    index as f32 - last as f32
                } else {
                    index as f32
                };
                glyph.y_offset += step * dy.abs() * size * if dy > 0.0 { 1.0 } else { -1.0 };
            }
            item.bbox.width = canonical_f64(item.bbox.width + f64::from(removed));
        }
        laid.width = canonical_f64(laid.width + f64::from(removed));
        Some(laid)
    }

    fn layout_glyph_run_with_unicode(
        &mut self,
        font_id: FontId,
        font_bytes: &[u8],
        size: f32,
        shape_text: &str,
        semantic_unicode: &str,
    ) -> LaidOutMath {
        let mut shaped = shape_text_run(font_bytes, size, shape_text);
        for (index, glyph) in shaped.glyphs.iter_mut().enumerate() {
            glyph.unicode_cluster = match index {
                0 => semantic_unicode.to_owned(),
                _ => String::new(),
            };
        }
        let width = f64::from(shaped.total_advance_pt).max(0.0);
        let (v_asc, v_desc) = text_visual_bounds(font_bytes, size, shape_text);
        let ascent = v_asc.max(f64::from(size) * 0.72);
        let descent = v_desc.max(f64::from(size) * 0.22);
        let run = GlyphRun {
            font: font_id,
            font_size_pt: size,
            color: self.color,
            origin: Point { x: 0.0, y: 0.0 },
            glyphs: shaped.glyphs,
        };
        let bbox = Rect {
            x: 0.0,
            y: -ascent,
            width,
            height: ascent + descent,
        };
        let item = SceneItem {
            id: self.next_item_id(),
            bbox,
            span: self.current_span,
            struct_tag: Some(self.tag()),
            kind: SceneKind::GlyphRun(run),
        };
        LaidOutMath {
            items: vec![item],
            width: canonical_f64(width),
            ascent,
            descent,
            visual_top: -v_asc,
        }
    }
}

fn to_blackboard_char(ch: char) -> char {
    match ch {
        'C' => 'ℂ',
        'H' => 'ℍ',
        'N' => 'ℕ',
        'P' => 'ℙ',
        'Q' => 'ℚ',
        'R' => 'ℝ',
        'Z' => 'ℤ',
        'A'..='Z' => char::from_u32(0x1D538 + (ch as u32 - 'A' as u32)).unwrap_or(ch),
        'a'..='z' => char::from_u32(0x1D552 + (ch as u32 - 'a' as u32)).unwrap_or(ch),
        '0'..='9' => char::from_u32(0x1D7D8 + (ch as u32 - '0' as u32)).unwrap_or(ch),
        _ => ch,
    }
}

fn to_calligraphic_char(ch: char) -> char {
    match ch {
        'B' => 'ℬ',
        'E' => 'ℰ',
        'F' => 'ℱ',
        'H' => 'ℋ',
        'I' => 'ℐ',
        'L' => 'ℒ',
        'M' => 'ℳ',
        'R' => 'ℛ',
        'A'..='Z' => char::from_u32(0x1D49C + (ch as u32 - 'A' as u32)).unwrap_or(ch),
        _ => ch,
    }
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// Plain Unicode for a formula in a title or bookmark, where no math layout happens.
pub(crate) fn math_to_plain(latex: &str) -> String {
    let mut out = String::new();
    push_plain_math(&parse_math(latex), &mut out);
    out
}

fn push_plain_math(node: &MathNode, out: &mut String) {
    let script = |node: &Option<Box<MathNode>>, mark: char, digits: &str, out: &mut String| {
        let Some(node) = node else { return };
        let mut text = String::new();
        push_plain_math(node, &mut text);
        let raised: Option<String> = text
            .chars()
            .map(|c| match c {
                '+' => digits.chars().nth(10),
                '-' | '−' => digits.chars().nth(11),
                'n' => digits.chars().nth(12),
                _ => c
                    .to_digit(10)
                    .and_then(|digit| digits.chars().nth(digit as usize)),
            })
            .collect();
        match raised {
            Some(raised) => out.push_str(&raised),
            None => {
                out.push(mark);
                out.push_str(&text);
            }
        }
    };
    const SUPERSCRIPTS: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻ⁿ";
    const SUBSCRIPTS: &str = "₀₁₂₃₄₅₆₇₈₉₊₋";
    match node {
        MathNode::Seq(children) => {
            for child in children {
                push_plain_math(child, out);
            }
        }
        MathNode::Text(text) | MathNode::StyledText { text, .. } => {
            out.push_str(&text.replace('ℓ', "l"));
        }
        MathNode::Styled {
            style: MathFontStyle::Blackboard,
            inner,
        } => {
            let mut text = String::new();
            push_plain_math(inner, &mut text);
            out.extend(text.chars().map(to_blackboard_char));
        }
        MathNode::Styled { inner, .. } => push_plain_math(inner, out),
        MathNode::Op(op) => {
            out.push(' ');
            out.push_str(op);
            out.push(' ');
        }
        MathNode::Space(width) => {
            if *width > 0 {
                out.push(' ');
            }
        }
        MathNode::BigOp {
            symbol, sub, sup, ..
        } => {
            out.push_str(symbol);
            script(sub, '_', SUBSCRIPTS, out);
            script(sup, '^', SUPERSCRIPTS, out);
        }
        MathNode::Script { base, sub, sup } => {
            push_plain_math(base, out);
            script(sub, '_', SUBSCRIPTS, out);
            script(sup, '^', SUPERSCRIPTS, out);
        }
        MathNode::Accent { base, .. } | MathNode::OverUnder { base, .. } => {
            push_plain_math(base, out);
        }
        MathNode::Frac { num, den, .. } => {
            push_plain_math(num, out);
            out.push('/');
            push_plain_math(den, out);
        }
        MathNode::Sqrt { radicand, .. } => {
            out.push('√');
            push_plain_math(radicand, out);
        }
        MathNode::Delimited { left, right, body } => {
            out.push_str(left.as_str());
            push_plain_math(body, out);
            out.push_str(right.as_str());
        }
        MathNode::SizedDelim { kind, .. } => out.push_str(kind.as_str()),
        MathNode::Matrix { .. } | MathNode::AlignRows(_) | MathNode::DisplayStyle(_) => {}
    }
}

fn font_has_char(font_bytes: &[u8], ch: char) -> bool {
    let Ok(face) = TtfFace::parse(font_bytes, 0) else {
        return false;
    };
    face.glyph_index(ch).is_some()
}

fn text_visual_bounds(font_bytes: &[u8], size_pt: f32, text: &str) -> (f64, f64) {
    let fallback = (f64::from(size_pt) * 0.72, f64::from(size_pt) * 0.22);
    let Ok(face) = TtfFace::parse(font_bytes, 0) else {
        return fallback;
    };
    let upem = f64::from(face.units_per_em().max(1));
    let scale = f64::from(size_pt) / upem;
    let mut max_asc = 0.0f64;
    let mut max_desc = 0.0f64;
    let mut any = false;
    for ch in text.chars() {
        if let Some(gid) = face.glyph_index(ch)
            && let Some(bb) = face.glyph_bounding_box(gid)
        {
            any = true;
            max_asc = max_asc.max(f64::from(bb.y_max) * scale);
            max_desc = max_desc.max((-f64::from(bb.y_min)) * scale);
        }
    }
    if any {
        (max_asc.max(f64::from(size_pt) * 0.45), max_desc.max(0.0))
    } else {
        fallback
    }
}

fn stroked_path_bbox(path: &PathItem, stroke_w: f64) -> Rect {
    let half = stroke_w * 0.5;
    match path_bounds(&path.commands) {
        Ok(Some(r)) => Rect {
            x: canonical_f64(r.x - half),
            y: canonical_f64(r.y - half),
            width: canonical_f64((r.width + stroke_w).max(0.0)),
            height: canonical_f64((r.height + stroke_w).max(0.0)),
        },
        _ => Rect::ZERO,
    }
}

#[inline]
fn canonical_f64(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 { 0.0 } else { v }
}

pub(crate) fn shift_items(items: &mut [SceneItem], dx: f64, dy: f64) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    for item in items {
        item.bbox.x = canonical_f64(item.bbox.x + dx);
        item.bbox.y = canonical_f64(item.bbox.y + dy);
        match &mut item.kind {
            SceneKind::GlyphRun(run) => {
                run.origin.x = canonical_f64(run.origin.x + dx);
                run.origin.y = canonical_f64(run.origin.y + dy);
            }
            SceneKind::Path(path) => {
                for cmd in &mut path.commands {
                    match cmd {
                        PathCmd::MoveTo(p) | PathCmd::LineTo(p) => {
                            p.x = canonical_f64(p.x + dx);
                            p.y = canonical_f64(p.y + dy);
                        }
                        PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                            ctrl1.x = canonical_f64(ctrl1.x + dx);
                            ctrl1.y = canonical_f64(ctrl1.y + dy);
                            ctrl2.x = canonical_f64(ctrl2.x + dx);
                            ctrl2.y = canonical_f64(ctrl2.y + dy);
                            to.x = canonical_f64(to.x + dx);
                            to.y = canonical_f64(to.y + dy);
                        }
                        PathCmd::Close => {}
                    }
                }
            }
            SceneKind::Image(img) => {
                img.dest_rect.x = canonical_f64(img.dest_rect.x + dx);
                img.dest_rect.y = canonical_f64(img.dest_rect.y + dy);
            }
            SceneKind::LinkAnnotation(link) => {
                link.rect.x = canonical_f64(link.rect.x + dx);
                link.rect.y = canonical_f64(link.rect.y + dy);
            }
            SceneKind::Group(g) => {
                shift_items(&mut g.children, dx, dy);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_groups_are_cut_off_with_a_diagnostic() {
        let depth = 10_000;
        let src = format!("{}x{}", "{".repeat(depth), "}".repeat(depth));
        let (_, diagnostics) = parse_math_with_diags(&src);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d.message.contains("nested more than"))
                .count(),
            1
        );
        let frac = "\\frac".repeat(depth);
        let (_, diagnostics) = parse_math_with_diags(&frac);
        assert!(!diagnostics.is_empty());
    }
}
