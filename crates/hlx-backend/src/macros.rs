//! User definitions (`\newcommand`, `\def`, `\let`, `\newenvironment`, ...) and their expansion.

use std::collections::BTreeMap;

/// Maximum permitted recursive macro expansion depth.
pub(crate) const MAX_MACRO_DEPTH: usize = 64;

/// Largest expansion, in bytes, produced for one formula. Stops macros that double at every level.
const MAX_EXPANSION_BYTES: usize = 1 << 18;

/// Largest number of macro expansions in one formula. Stops fan-out whose output stays empty.
const MAX_MACRO_EXPANSIONS: usize = 1 << 16;

/// User-defined macro.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct MacroDef {
    pub(crate) name: String,
    pub(crate) argc: u8,
    pub(crate) default_opt: Option<String>,
    pub(crate) body: String,
    /// `body` is a built-in command saved by `\let` and must not be looked up again.
    pub(crate) primitive: bool,
}

impl MacroDef {
    /// Whether the macro produces block structure, so it must expand before blocks are split.
    fn is_block_level(&self) -> bool {
        ["\\begin{", "\\end{", "\\[", "\\]", "$$", "\\item"]
            .iter()
            .any(|marker| self.body.contains(marker))
    }
}

/// User-defined environment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EnvDef {
    pub(crate) name: String,
    pub(crate) argc: u8,
    pub(crate) default_opt: Option<String>,
    pub(crate) begin: String,
    pub(crate) end: String,
}

/// Result of parsing one definition command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Definition {
    Macro {
        def: MacroDef,
        only_if_missing: bool,
    },
    Environment(EnvDef),
}

/// Macros and environments defined so far.
#[derive(Debug, Clone, Default)]
pub(crate) struct MacroEnv {
    macros: BTreeMap<String, MacroDef>,
    environments: BTreeMap<String, EnvDef>,
    /// Cheap fingerprint updated whenever any macro is added or redefined.
    pub(crate) fingerprint: u64,
}

impl MacroEnv {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn define(&mut self, definition: Definition) {
        match definition {
            Definition::Macro {
                def,
                only_if_missing,
            } => {
                if only_if_missing && self.get(&def.name).is_some() {
                    return;
                }
                self.macros.insert(def.name.clone(), def);
                self.recompute_fingerprint();
            }
            Definition::Environment(env) => {
                self.environments.insert(env.name.clone(), env);
            }
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<&MacroDef> {
        self.macros.get(name)
    }

    pub(crate) fn environment(&self, name: &str) -> Option<&EnvDef> {
        self.environments.get(name)
    }

    fn recompute_fingerprint(&mut self) {
        let digest = crate::eval::hash_of(&self.macros);
        self.fingerprint = digest
            .iter()
            .take(8)
            .fold(0, |acc, &b| (acc << 8) | u64::from(b));
    }

    /// Expands user macros in the math source `src`.
    pub(crate) fn expand_math(&self, src: &str) -> MathSource {
        let mut out = MathSource {
            text: String::with_capacity(src.len()),
            chunks: Vec::new(),
            runaway: None,
        };
        if self.macros.is_empty() || !src.contains('\\') {
            out.push_verbatim(src, 0);
            return out;
        }
        let mut runaway = None;
        let mut expansions = 0;
        self.expand_into(
            src,
            0,
            &|_| true,
            &mut runaway,
            &mut expansions,
            &mut |piece, offset, raw| {
                if raw {
                    out.push_verbatim(piece, offset);
                } else {
                    out.push_expansion(piece, offset);
                }
                out.text.len()
            },
        );
        out.runaway = runaway;
        out
    }

    /// Expands the macros in `src` that produce block structure, such as `\be` for
    /// `\begin{equation}`. Returns `None` if there are none.
    pub(crate) fn expand_block_macros(&self, src: &str) -> Option<String> {
        let used = self
            .macros
            .values()
            .any(|m| m.is_block_level() && src.contains(&format!("\\{}", m.name)));
        if !used {
            return None;
        }
        let mut out = String::with_capacity(src.len());
        let mut runaway = None;
        let mut expansions = 0;
        self.expand_into(
            src,
            0,
            &MacroDef::is_block_level,
            &mut runaway,
            &mut expansions,
            &mut |piece, _, _| {
                push_separated(&mut out, piece);
                out.len()
            },
        );
        (out != src).then_some(out)
    }

    /// Walks `src`, handing `emit` each stretch of text with its offset and whether it is verbatim
    /// source rather than an expansion. `emit` returns the output length so far.
    fn expand_into(
        &self,
        src: &str,
        depth: usize,
        wanted: &dyn Fn(&MacroDef) -> bool,
        runaway: &mut Option<String>,
        expansions: &mut usize,
        emit: &mut dyn FnMut(&str, usize, bool) -> usize,
    ) {
        let mut pos = 0usize;
        let mut copied = 0usize;
        while let Some(rel) = src.get(pos..).and_then(|s| s.find('\\')) {
            let start = pos + rel;
            let name = control_word(&src[start + 1..]);
            if name.is_empty() {
                let next = src[start + 1..].chars().next().map_or(0, char::len_utf8);
                pos = start + 1 + next;
                continue;
            }
            pos = start + 1 + name.len();
            let Some(def) = self.macros.get(name).filter(|d| wanted(d)) else {
                continue;
            };
            if copied < start {
                emit(&src[copied..start], copied, true);
            }
            let (expanded, consumed) = expand_macro(def, &src[pos..]);
            pos += consumed;
            copied = pos;
            if def.primitive {
                emit(&expanded, start, false);
            } else if depth >= MAX_MACRO_DEPTH
                || *expansions >= MAX_MACRO_EXPANSIONS
                || runaway.is_some()
            {
                runaway.get_or_insert_with(|| name.to_owned());
            } else {
                *expansions += 1;
                let mut nested = String::new();
                self.expand_into(
                    &expanded,
                    depth + 1,
                    wanted,
                    runaway,
                    expansions,
                    &mut |piece, _, _| {
                        if nested.len() < MAX_EXPANSION_BYTES {
                            push_separated(&mut nested, piece);
                        }
                        nested.len()
                    },
                );
                if emit(&nested, start, false) >= MAX_EXPANSION_BYTES {
                    runaway.get_or_insert_with(|| name.to_owned());
                }
            }
            if runaway.is_some() {
                return;
            }
        }
        if copied < src.len() {
            emit(&src[copied..], copied, true);
        }
    }
}

/// Math source after macro expansion, with a mapping back to the text that the user wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MathSource {
    pub(crate) text: String,
    /// `(offset in text, offset in source, verbatim)` in ascending order.
    chunks: Vec<(usize, usize, bool)>,
    /// Macro that never stopped expanding.
    pub(crate) runaway: Option<String>,
}

impl MathSource {
    fn push_verbatim(&mut self, piece: &str, source: usize) {
        if needs_separator(&self.text, piece) {
            self.text.push(' ');
        }
        self.chunks.push((self.text.len(), source, true));
        self.text.push_str(piece);
    }

    fn push_expansion(&mut self, piece: &str, source: usize) {
        self.chunks.push((self.text.len(), source, false));
        push_separated(&mut self.text, piece);
    }

    /// Source offset of `offset` in the expanded text.
    pub(crate) fn to_source(&self, offset: usize) -> usize {
        let index = self
            .chunks
            .partition_point(|&(start, _, _)| start <= offset);
        match index.checked_sub(1).and_then(|i| self.chunks.get(i)) {
            Some(&(start, source, true)) => source + (offset - start),
            Some(&(_, source, false)) => source,
            None => 0,
        }
    }

    /// Offset in the expanded text of the source offset `source`.
    pub(crate) fn to_expanded(&self, source: usize) -> usize {
        let index = self.chunks.partition_point(|&(_, s, _)| s <= source);
        let next = self.chunks.get(index).map_or(self.text.len(), |c| c.0);
        match index.checked_sub(1).and_then(|i| self.chunks.get(i)) {
            Some(&(start, from, true)) => (start + (source - from)).min(next),
            Some(&(start, _, false)) => start,
            None => 0,
        }
    }
}

/// Letters that `src` starts with.
pub(crate) fn control_word(src: &str) -> &str {
    let len = src
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(src.len());
    &src[..len]
}

/// Whether `next` would extend a control word that `out` ends with, as in `\alpha` + `x`.
fn needs_separator(out: &str, next: &str) -> bool {
    if !next.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return false;
    }
    let stem = out.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let backslashes = stem.len() - stem.trim_end_matches('\\').len();
    stem.len() < out.len() && backslashes % 2 == 1
}

fn push_separated(out: &mut String, piece: &str) {
    if needs_separator(out, piece) {
        out.push(' ');
    }
    out.push_str(piece);
}

/// Reads command arguments from the start of a string.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ArgReader<'a> {
    src: &'a str,
    pub(crate) pos: usize,
}

impl<'a> ArgReader<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    pub(crate) fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    /// Offset of the next argument, past whitespace that is not a paragraph break.
    fn next_start(&self) -> usize {
        let rest = self.rest();
        let ws = rest.len() - rest.trim_start().len();
        if rest[..ws].matches('\n').count() > 1 {
            return self.src.len();
        }
        self.pos + ws
    }

    pub(crate) fn star(&mut self) -> bool {
        let starred = self.rest().starts_with('*');
        self.pos += usize::from(starred);
        starred
    }

    /// Consumes `[...]`.
    pub(crate) fn optional(&mut self) -> Option<&'a str> {
        let start = self.next_start();
        let inner = self.src.get(start..)?.strip_prefix('[')?;
        let len = closing_bracket(inner)?;
        self.pos = start + 1 + len + 1;
        Some(&inner[..len])
    }

    /// Consumes `{...}`.
    pub(crate) fn group(&mut self) -> Option<&'a str> {
        let start = self.next_start();
        let rest = self.src.get(start..)?;
        let len = group_len(rest)?;
        self.pos = start + len;
        Some(&rest[1..len - 1])
    }

    /// Consumes `\name`, returning `name`.
    pub(crate) fn control(&mut self) -> Option<&'a str> {
        let start = self.next_start();
        let name = control_word(self.src.get(start..)?.strip_prefix('\\')?);
        if name.is_empty() {
            return None;
        }
        self.pos = start + 1 + name.len();
        Some(name)
    }

    /// Consumes a mandatory argument the way TeX does: a group, a command, or one character.
    pub(crate) fn token(&mut self) -> Option<&'a str> {
        if let Some(group) = self.group() {
            return Some(group);
        }
        let start = self.next_start();
        if self.control().is_none() {
            let rest = self.src.get(start..)?;
            let first = rest.chars().next()?;
            if matches!(first, '{' | '}' | '$' | '&') {
                return None;
            }
            let second = if first == '\\' {
                rest.chars().nth(1).map_or(0, char::len_utf8)
            } else {
                0
            };
            self.pos = start + first.len_utf8() + second;
        }
        self.src.get(start..self.pos)
    }
}

/// Byte length of the balanced `{...}` group that `src` starts with.
pub(crate) fn group_len(src: &str) -> Option<usize> {
    if !src.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, b) in src.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Offset of the `]` that closes an option whose `[` was already consumed.
fn closing_bracket(inner: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in inner.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.checked_sub(1)?,
            b']' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// Parses the definition command that `src` starts with, returning it and its length.
pub(crate) fn parse_definition(src: &str, known: &MacroEnv) -> Option<(Definition, usize)> {
    let mut args = ArgReader::new(src);
    let command = args.control()?;
    let starred = args.star();
    let definition = match command {
        "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand" => {
            let name = macro_name(&mut args)?;
            let (argc, default_opt) = signature(&mut args);
            Definition::Macro {
                def: MacroDef {
                    name,
                    argc,
                    default_opt,
                    body: args.group()?.to_owned(),
                    primitive: false,
                },
                only_if_missing: command == "providecommand",
            }
        }
        "DeclareMathOperator" => {
            let name = macro_name(&mut args)?;
            let star = if starred { "*" } else { "" };
            simple_macro(name, format!("\\operatorname{star}{{{}}}", args.group()?))
        }
        "def" | "gdef" | "edef" | "xdef" => {
            let name = args.control()?.to_owned();
            let rest = args.rest();
            let parameters = &rest[..rest.find('{')?];
            let argc = parameters.matches('#').count();
            // Parameters delimited by other text are not supported.
            if parameters
                .chars()
                .any(|c| c != '#' && !c.is_ascii_digit() && !c.is_whitespace())
            {
                return None;
            }
            args.pos += parameters.len();
            Definition::Macro {
                def: MacroDef {
                    name,
                    argc: u8::try_from(argc).ok()?.min(9),
                    default_opt: None,
                    body: args.group()?.to_owned(),
                    primitive: false,
                },
                only_if_missing: false,
            }
        }
        "let" => {
            let name = args.control()?.to_owned();
            let start = args.next_start();
            if src.get(start..).is_some_and(|s| s.starts_with('=')) {
                args.pos = start + 1;
            }
            let target = args.token()?;
            match target.strip_prefix('\\').and_then(|t| known.get(t)) {
                Some(existing) => Definition::Macro {
                    def: MacroDef {
                        name,
                        ..existing.clone()
                    },
                    only_if_missing: false,
                },
                None => Definition::Macro {
                    def: MacroDef {
                        name,
                        argc: 0,
                        default_opt: None,
                        body: target.to_owned(),
                        primitive: true,
                    },
                    only_if_missing: false,
                },
            }
        }
        "newenvironment" | "renewenvironment" => {
            let name = args.group()?.trim().to_owned();
            let (argc, default_opt) = signature(&mut args);
            Definition::Environment(EnvDef {
                name,
                argc,
                default_opt,
                begin: args.group()?.to_owned(),
                end: args.group()?.to_owned(),
            })
        }
        _ => return None,
    };
    Some((definition, args.pos))
}

/// `text` with the environment and math delimiters inside its definitions blanked out, byte for
/// byte, or `None` when no definition holds an unmatched one.
///
/// Definitions such as `\newcommand{\be}{\begin{equation}}` split an environment over two bodies,
/// which no grammar can pair up. The parsers read the masked text and every range they return
/// still fits the original.
pub(crate) fn mask_split_definitions(text: &str) -> Option<String> {
    const COMMANDS: [&str; 10] = [
        "\\newcommand",
        "\\renewcommand",
        "\\providecommand",
        "\\DeclareRobustCommand",
        "\\def\\",
        "\\gdef\\",
        "\\edef\\",
        "\\xdef\\",
        "\\newenvironment",
        "\\renewenvironment",
    ];
    let known = MacroEnv::new();
    let mut masked: Option<String> = None;
    let mut pos = 0;
    while let Some(found) = text.get(pos..).and_then(|rest| rest.find('\\')) {
        let start = pos + found;
        pos = start + 1;
        let source = &text[start..];
        if !COMMANDS.iter().any(|command| source.starts_with(command)) {
            continue;
        }
        let Some((definition, len)) = parse_definition(source, &known) else {
            continue;
        };
        pos = start + len;
        let split = match &definition {
            Definition::Macro { def, .. } => has_unmatched_delimiter(&def.body),
            Definition::Environment(env) => {
                has_unmatched_delimiter(&env.begin) || has_unmatched_delimiter(&env.end)
            }
        };
        if split {
            let blanked = source[..len]
                .replace("\\begin", "xbegin")
                .replace("\\end", "xend")
                .replace("\\[", "xx")
                .replace("\\]", "xx")
                .replace('$', "x");
            masked
                .get_or_insert_with(|| text.to_owned())
                .replace_range(start..start + len, &blanked);
        }
    }
    masked
}

fn has_unmatched_delimiter(body: &str) -> bool {
    let count = |needle: &str| body.matches(needle).count();
    count("\\begin{") != count("\\end{")
        || count("\\[") - count("\\\\[") != count("\\]")
        || (count("$") - count("\\$")) % 2 != 0
}

fn simple_macro(name: String, body: String) -> Definition {
    Definition::Macro {
        def: MacroDef {
            name,
            argc: 0,
            default_opt: None,
            body,
            primitive: false,
        },
        only_if_missing: false,
    }
}

/// `\name` or `{\name}`.
fn macro_name(args: &mut ArgReader<'_>) -> Option<String> {
    let name = match args.group() {
        Some(group) => group.trim().trim_start_matches('\\'),
        None => args.control()?,
    };
    (!name.is_empty()).then(|| name.to_owned())
}

/// `[argc][default]`.
fn signature(args: &mut ArgReader<'_>) -> (u8, Option<String>) {
    let argc = args
        .optional()
        .and_then(|n| n.trim().parse::<u8>().ok())
        .unwrap_or(0)
        .min(9);
    let default_opt = args.optional().map(str::to_owned);
    (argc, default_opt)
}

/// Reads the arguments of a macro or environment from `rest`, returning them and their length.
pub(crate) fn read_arguments(
    argc: u8,
    default_opt: Option<&str>,
    rest: &str,
) -> (Vec<String>, usize) {
    let mut reader = ArgReader::new(rest);
    let mut args = Vec::with_capacity(usize::from(argc));
    for index in 0..argc {
        let arg = match default_opt {
            Some(default) if index == 0 => reader.optional().unwrap_or(default),
            _ => reader.token().unwrap_or(""),
        };
        args.push(arg.to_owned());
    }
    (args, reader.pos)
}

/// Replaces `#1`..`#9` in `body`.
pub(crate) fn substitute(body: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(hash) = rest.find('#') {
        push_separated(&mut out, &rest[..hash]);
        let after = &rest[hash + 1..];
        match after.chars().next() {
            Some(d) if d.is_ascii_digit() => {
                let index = usize::from(d as u8 - b'0');
                if let Some(arg) = index.checked_sub(1).and_then(|i| args.get(i)) {
                    push_separated(&mut out, arg);
                }
                rest = &after[1..];
            }
            Some('#') => {
                out.push('#');
                rest = &after[1..];
            }
            _ => {
                out.push('#');
                rest = after;
            }
        }
    }
    push_separated(&mut out, rest);
    out
}

/// Expands `def` with the arguments at the start of `rest`, returning their length too.
pub(crate) fn expand_macro(def: &MacroDef, rest: &str) -> (String, usize) {
    if def.argc == 0 {
        return (substitute(&def.body, &[]), 0);
    }
    let (args, consumed) = read_arguments(def.argc, def.default_opt.as_deref(), rest);
    (substitute(&def.body, &args), consumed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn masks_only_definitions_that_split_an_environment() {
        let text = "\\newcommand{\\be}{\\begin{equation}}\n\\newcommand{\\ok}{$x$ \\begin{a}\\end{a}}\n$y$";
        let masked = mask_split_definitions(text).unwrap();
        assert_eq!(masked.len(), text.len());
        assert!(masked.starts_with("\\newcommand{\\be}{xbegin{equation}}\n"));
        assert!(masked.ends_with("{$x$ \\begin{a}\\end{a}}\n$y$"));
        assert_eq!(
            mask_split_definitions("\\newcommand{\\a}{\\\\[2pt] \\$5}"),
            None
        );
    }

    fn env(definitions: &[&str]) -> MacroEnv {
        let mut env = MacroEnv::new();
        for src in definitions {
            let (definition, len) = parse_definition(src, &env).unwrap();
            assert_eq!(len, src.len(), "{src}");
            env.define(definition);
        }
        env
    }

    #[test]
    fn expands_every_definition_form() {
        let env = env(&[
            r"\newcommand{\R}{\mathbb{R}}",
            r"\newcommand*\norm[1]{\left\lVert #1 \right\rVert}",
            r"\newcommand{\pair}[2][0]{(#1,#2)}",
            r"\def\eps{\varepsilon}",
            r"\def\ip#1#2{\langle #1,#2\rangle}",
            r"\let\oldphi\phi",
            r"\renewcommand{\phi}{\oldphi'}",
            r"\DeclareMathOperator*{\argmin}{arg\,min}",
        ]);
        for (src, expected) in [
            (r"x \in \R^n", r"x \in \mathbb{R}^n"),
            (r"\norm{x}y", r"\left\lVert x \right\rVert y"),
            (r"\norm x", r"\left\lVert x \right\rVert"),
            (r"\pair{a}\pair[b]c", r"(0,a)(b,c)"),
            (r"\eps\eps", r"\varepsilon\varepsilon"),
            (r"\ip\eps{y}z", r"\langle \varepsilon,y\rangle z"),
            (r"\phi", r"\phi'"),
            (r"\argmin_x", r"\operatorname*{arg\,min}_x"),
            (r"a \\ \Rx \%", r"a \\ \Rx \%"),
        ] {
            assert_eq!(env.expand_math(src).text, expected, "{src}");
        }
    }

    #[test]
    fn maps_offsets_both_ways() {
        let env = env(&[r"\newcommand{\R}{\mathbb{R}}"]);
        let src = r"a \R b";
        let math = env.expand_math(src);
        assert_eq!(math.text, r"a \mathbb{R} b");
        assert_eq!(math.to_source(math.text.len() - 1), src.len() - 1);
        assert_eq!(math.to_source(5), 2);
        assert_eq!(math.to_expanded(2), 2);
        assert_eq!(math.to_expanded(src.len() - 1), math.text.len() - 1);
    }

    #[test]
    fn runaway_macros_stop() {
        let env = env(&[r"\def\a{\a\a}", r"\def\b{\b}"]);
        assert_eq!(env.expand_math(r"\a").runaway.as_deref(), Some("a"));
        assert_eq!(env.expand_math(r"\b").runaway.as_deref(), Some("b"));
        let mut doubling = MacroEnv::new();
        for (name, next) in ('a'..='z').zip('b'..='z') {
            let src = format!("\\def\\{name}{{\\{next}\\{next}}}");
            doubling.define(parse_definition(&src, &doubling).unwrap().0);
        }
        doubling.define(parse_definition(r"\def\z{xxxxxxxx}", &doubling).unwrap().0);
        let out = doubling.expand_math(r"\a");
        assert!(out.runaway.is_some());
        assert!(out.text.len() <= 2 * MAX_EXPANSION_BYTES);
    }

    #[test]
    fn only_block_macros_expand_before_splitting() {
        let env = env(&[
            r"\newcommand{\be}{\begin{equation}}",
            r"\newcommand{\ee}{\end{equation}}",
            r"\newcommand{\R}{\mathbb{R}}",
        ]);
        assert_eq!(
            env.expand_block_macros(r"\be \R \ee").as_deref(),
            Some(r"\begin{equation} \R \end{equation}")
        );
        assert_eq!(env.expand_block_macros(r"$\R$"), None);
    }
}
