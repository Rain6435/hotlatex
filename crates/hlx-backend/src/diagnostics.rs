use hlx_span::{SourceLocation, SpanId};
use serde::{Deserialize, Serialize};

/// Diagnostic severity reported by a compiler backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    /// Fatal or recovering syntax/semantic error.
    Error,
    /// Non-fatal warning such as an unknown package or undefined reference.
    Warning,
    /// Informational message.
    Info,
}

/// Stable machine-readable diagnostic code emitted by `hlx-backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagnosticCode {
    /// Generic syntax error reported by the incremental parser.
    SyntaxError,
    /// Unclosed `{` brace group.
    UnclosedGroup,
    /// Missing `\end{...}` matching a `\begin{...}` environment.
    UnclosedEnvironment,
    /// Unrecognized LaTeX command or control sequence.
    UnknownCommand,
    /// Unrecognized external package in `\usepackage`.
    UnknownPackage,
    /// `\newcommand` expansion exceeded the recursion depth limit.
    MacroRecursionLimit,
    /// Referenced file via `\input` or `\include` was not found in the VFS.
    MissingFile,
    /// Referenced image via `\includegraphics` was missing or invalid.
    MissingImage,
    /// Cross-reference `\ref`, `\eqref`, or `\pageref` target label was not defined.
    UndefinedReference,
    /// File could not be decoded as valid UTF-8.
    InvalidUtf8,
    /// Non-fatal layout warning.
    LayoutWarning,
    /// Overfull vertical box warning (e.g., float exceeding column/page height).
    OverfullVBox,
    /// Recognized content that this backend cannot draw, or draws in a simplified form.
    Unsupported,
}

/// Compiler-grade diagnostic linking an issue back to its source span and line/column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Severity level.
    pub severity: Severity,
    /// Machine-readable diagnostic code.
    pub code: DiagnosticCode,
    /// Stable source span identifier (`SpanId::DETACHED` when unavailable).
    pub span: SpanId,
    /// Resolved line/column location when available.
    pub location: Option<SourceLocation>,
    /// Human-readable description of the diagnostic.
    pub message: String,
    /// Optional actionable suggestion (e.g., `"did you mean \\textbf?"`).
    pub suggestion: Option<String>,
}

impl Diagnostic {
    /// Constructs a new [`Diagnostic`].
    #[must_use]
    pub fn new(
        severity: Severity,
        code: DiagnosticCode,
        span: SpanId,
        location: Option<SourceLocation>,
        message: impl Into<String>,
        suggestion: Option<String>,
    ) -> Self {
        Self {
            severity,
            code,
            span,
            location,
            message: message.into(),
            suggestion,
        }
    }
}

/// Sorted list of known LaTeX command names (without leading `\`) used for fuzzy suggestions.
const KNOWN_COMMANDS: &[&str] = &[
    "Delta",
    "Gamma",
    "Huge",
    "LARGE",
    "Lambda",
    "Large",
    "Omega",
    "Phi",
    "Pi",
    "Psi",
    "Sigma",
    "Theta",
    "Upsilon",
    "Xi",
    "addbibresource",
    "alpha",
    "approx",
    "author",
    "begin",
    "beta",
    "bibliography",
    "bibliographystyle",
    "cap",
    "caption",
    "cdot",
    "centering",
    "chapter",
    "chi",
    "cite",
    "citep",
    "citet",
    "clearpage",
    "color",
    "cos",
    "cup",
    "date",
    "delta",
    "det",
    "dim",
    "div",
    "documentclass",
    "emph",
    "end",
    "epsilon",
    "eqref",
    "equiv",
    "eta",
    "exists",
    "exp",
    "footnote",
    "forall",
    "footnotesize",
    "frac",
    "gamma",
    "ge",
    "geq",
    "hline",
    "href",
    "huge",
    "in",
    "include",
    "includegraphics",
    "infty",
    "input",
    "int",
    "iota",
    "item",
    "kappa",
    "label",
    "lambda",
    "large",
    "le",
    "leftarrow",
    "leq",
    "lim",
    "ln",
    "log",
    "maketitle",
    "max",
    "min",
    "mu",
    "nabla",
    "neq",
    "newcommand",
    "newline",
    "newpage",
    "noindent",
    "normalsize",
    "nocite",
    "notin",
    "nu",
    "omega",
    "pageref",
    "par",
    "partial",
    "phi",
    "pi",
    "pm",
    "printbibliography",
    "prod",
    "providecommand",
    "psi",
    "quad",
    "qquad",
    "ref",
    "renewcommand",
    "rho",
    "rightarrow",
    "scriptsize",
    "section",
    "sigma",
    "sim",
    "sin",
    "small",
    "sqrt",
    "subset",
    "subseteq",
    "subsection",
    "subsubsection",
    "sum",
    "supset",
    "tableofcontents",
    "tan",
    "tau",
    "text",
    "textbf",
    "textcolor",
    "textit",
    "textrm",
    "textsc",
    "textsf",
    "texttt",
    "theta",
    "times",
    "tiny",
    "title",
    "underline",
    "upsilon",
    "url",
    "usepackage",
    "varepsilon",
    "varphi",
    "varrho",
    "vartheta",
    "vec",
    "vspace",
    "widehat",
    "widetilde",
    "xi",
    "zeta",
    "Big",
    "Bigg",
    "Biggl",
    "Biggr",
    "Bigl",
    "Bigr",
    "Leftarrow",
    "Leftrightarrow",
    "Rightarrow",
    "arg",
    "bar",
    "big",
    "bigcap",
    "bigcup",
    "bigg",
    "biggl",
    "biggr",
    "bigl",
    "bigr",
    "binom",
    "cdots",
    "lceil",
    "coprod",
    "ddot",
    "dot",
    "emptyset",
    "hat",
    "iiint",
    "iint",
    "inf",
    "langle",
    "ldots",
    "left",
    "lfloor",
    "limits",
    "mathbb",
    "mathbf",
    "mathcal",
    "mathit",
    "mathrm",
    "ne",
    "nolimits",
    "nonumber",
    "notag",
    "oint",
    "overbrace",
    "overline",
    "rangle",
    "rceil",
    "rfloor",
    "right",
    "sup",
    "tilde",
    "to",
    "underbrace",
    "alt",
    "balance",
    "bottomrule",
    "cline",
    "cmidrule",
    "columnsep",
    "midrule",
    "multicolumn",
    "onecolumn",
    "rule",
    "setlength",
    "toprule",
    "twocolumn",
    "bfseries",
    "centering",
    "itshape",
    "mathfrak",
    "newenvironment",
    "newtheorem",
    "operatorname",
    "paragraph",
    "textsuperscript",
    "varnothing",
    "verb",
];

/// Returns `true` if `name` (with or without leading `\`) is a known built-in LaTeX command.
pub(crate) fn is_known_command(name: &str) -> bool {
    let stripped = name.strip_prefix('\\').unwrap_or(name);
    let stripped = stripped.strip_suffix('*').unwrap_or(stripped);
    KNOWN_COMMANDS.contains(&stripped)
}

/// Returns a spelling suggestion (e.g., `"did you mean \\textbf?"`) if `name` is within
/// Levenshtein edit distance `<= 2` of a known supported LaTeX command.
///
/// `name` may be passed with or without a leading backslash.
#[must_use]
pub fn suggest_command(name: &str) -> Option<String> {
    let stripped = name.strip_prefix('\\').unwrap_or(name);
    let stripped = stripped.strip_suffix('*').unwrap_or(stripped);
    if stripped.is_empty() || stripped.len() > 40 {
        return None;
    }

    let max_dist = if stripped.len() <= 2 { 1 } else { 2 };
    let mut best: Option<(&'static str, usize)> = None;

    for &candidate in KNOWN_COMMANDS {
        if candidate == stripped {
            return None;
        }
        let len_diff = candidate.len().abs_diff(stripped.len());
        if len_diff > max_dist {
            continue;
        }
        let dist = levenshtein(stripped, candidate);
        if dist > 0 && dist <= max_dist {
            let replace = match best {
                None => true,
                Some((best_name, best_dist)) => {
                    dist < best_dist || (dist == best_dist && candidate < best_name)
                }
            };
            if replace {
                best = Some((candidate, dist));
            }
        }
    }

    best.map(|(cmd, _)| format!("did you mean \\{cmd}?"))
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let m = b_chars.len();
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr: Vec<usize> = vec![0; m + 1];

    for (i, ca) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let delete = prev[j + 1] + 1;
            let insert = curr[j] + 1;
            let sub = prev[j] + cost;
            curr[j + 1] = delete.min(insert).min(sub);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[m]
}
