//! Block structure inside environments: lists, theorems, quotations, and user environments.
//!
//! The body of an environment is split into blocks like the document itself, so a list item or a
//! theorem can hold paragraphs, equations, tables, and further lists.

use std::collections::BTreeMap;
use std::sync::Arc;

use hlx_span::{ByteRange, SpanId};
use hlx_vfs::VfsRead;

use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity, is_known_command};
use crate::eval::{
    BibEntryBlock, DocBlock, EvalCacheValue, EvalCtx, FloatPlacement, HashedParagraph, InlineAtom,
    LabelDef, TABLE_ENVIRONMENTS, TableDim, TextStyle, environment_len, extract_plain_text,
    offset_in, parse_table_dim, strip_environment_with_opt, table_content,
};
use crate::macros::{
    ArgReader, Definition, EnvDef, MathSource, parse_definition, read_arguments, substitute,
};
use crate::parser::{ExtractedBlock, ParsedFile, RawBlock, RawBlockKind};
use crate::parser_pure::PureSyntaxTree;
use crate::text::{
    EnumLabel, is_harmless_preamble_command, number_to_math, split_items, split_options,
    strip_braces, undrawable_environment, unit_to_math, unsupported_counter_command,
    unsupported_layout_setting,
};

/// Maximum nesting of environments evaluated as blocks.
const MAX_FLOW_DEPTH: usize = 24;

/// Space between a list label and the item text, in points.
pub(crate) const LABEL_SEP_PT: f64 = 5.0;

/// Look of a theorem-like environment (`\theoremstyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TheoremStyle {
    #[default]
    Plain,
    Definition,
    Remark,
}

#[derive(Debug, Clone)]
struct TheoremDef {
    title: String,
    /// Counter it counts with, or `None` if unnumbered.
    counter: Option<String>,
    style: TheoremStyle,
}

/// Counter that restarts whenever the number of its parent section changes.
#[derive(Debug, Clone, Default)]
struct ScopedCounter {
    within: Option<String>,
    parent: String,
    value: u32,
}

/// Content that starts the next paragraph.
#[derive(Debug)]
struct Pending {
    atoms: Vec<InlineAtom>,
    /// Indentation of the item text if this is a list label, or `None` for a run-in heading.
    hang: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Itemize,
    Enumerate,
    Description,
}

/// Evaluation state that environments change and restore.
#[derive(Debug, Default)]
pub(crate) struct FlowState {
    /// Style of new paragraphs, or `None` for plain body text.
    style: Option<TextStyle>,
    /// `\centering` or `center` is in effect.
    pub(crate) centered: bool,
    /// The paragraph being lowered is centered.
    pub(crate) paragraph_centered: bool,
    pending: Option<Pending>,
    /// Enclosing lists, outermost first.
    lists: Vec<ListKind>,
    /// Last number used at each `enumerate` level, for `resume`.
    enum_values: Vec<u32>,
    /// What a reference to the enclosing `enumerate` items shows.
    enum_references: Vec<String>,
    depth: usize,
    theorems: BTreeMap<String, TheoremDef>,
    theorem_style: TheoremStyle,
    counters: BTreeMap<String, ScopedCounter>,
    /// Set by `amsthm`, which ends theorem headings with a period.
    pub(crate) theorem_heads_end_with_period: bool,
    pub(crate) macro_expansions: usize,
    pub(crate) bib_items: Vec<(String, String)>,
}

impl<V: VfsRead> EvalCtx<'_, V> {
    pub(crate) fn warn(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        code: DiagnosticCode,
        message: String,
    ) {
        let span = block.span_for_offset(offset);
        let location = parsed
            .line_index
            .source_location(parsed.file_id, offset)
            .ok();
        self.diagnostics.push(Diagnostic::new(
            Severity::Warning,
            code,
            span,
            location,
            message,
            None,
        ));
    }

    pub(crate) fn warn_ignored_definition(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        source: &str,
    ) {
        let command = ArgReader::new(source).control().unwrap_or("def");
        self.warn(
            parsed,
            block,
            offset,
            DiagnosticCode::Unsupported,
            format!("this form of `\\{command}` is not supported; the definition is ignored"),
        );
    }

    pub(crate) fn apply_definition(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        definition: Definition,
    ) {
        if let Definition::Macro {
            def,
            only_if_missing,
        } = &definition
        {
            if *only_if_missing && is_known_command(&def.name) {
                self.warn(
                    parsed,
                    block,
                    offset,
                    DiagnosticCode::Unsupported,
                    format!(
                        "`\\providecommand{{\\{}}}` overrides the built-in command in the built-in backend",
                        def.name
                    ),
                );
            }
            if unsupported_counter_command(&def.name) {
                self.warn(
                    parsed,
                    block,
                    offset,
                    DiagnosticCode::Unsupported,
                    format!(
                        "redefining `\\{}` is ignored; the built-in backend uses its own numbering",
                        def.name
                    ),
                );
            }
        }
        self.macros.define(definition);
    }

    pub(crate) fn report_runaway_macro(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        math: &MathSource,
    ) {
        if let Some(name) = &math.runaway {
            self.warn(
                parsed,
                block,
                offset,
                DiagnosticCode::MacroRecursionLimit,
                format!("macro `\\{name}` never stops expanding"),
            );
            if let Some(last) = self.diagnostics.last_mut() {
                last.severity = Severity::Error;
            }
        }
    }

    /// Expands macros in an inline formula and reports its problems.
    pub(crate) fn math_atom(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        offset: usize,
        style: TextStyle,
        span: SpanId,
    ) -> InlineAtom {
        let math = self.macros.expand_math(source);
        self.report_runaway_macro(parsed, block, offset, &math);
        let latex = math.text.trim();
        let lead = math.text.len() - math.text.trim_start().len();
        self.collect_math_diags(parsed, block, latex, |o| offset + math.to_source(lead + o));
        InlineAtom::InlineMath {
            latex: latex.to_owned(),
            size_dp: style.size_dp,
            color: style.color,
            span,
        }
    }

    /// Text of `source` without formatting, for titles and link labels.
    pub(crate) fn plain_text(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
    ) -> String {
        let style = TextStyle::body(self.config.base_font_size_pt);
        let mut atoms = Vec::new();
        self.lower_inline_text(
            parsed,
            block,
            source,
            block.range.start,
            style,
            &mut atoms,
            &mut Vec::new(),
            0,
        );
        for atom in &mut atoms {
            if matches!(atom, InlineAtom::LineBreak) {
                *atom = InlineAtom::Text {
                    text: " ".to_owned(),
                    style,
                    span: block.span_id,
                };
            }
        }
        extract_plain_text(&atoms)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Math source and argument length of a siunitx command.
    pub(crate) fn quantity(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        command: &str,
        rest: &str,
    ) -> (String, usize) {
        let mut args = ArgReader::new(rest);
        let _ = args.optional();
        let mut parts = Vec::new();
        if matches!(command, "SI" | "qty" | "num" | "ang") {
            let number = args.group().unwrap_or("");
            parts.push(number_to_math(number));
            if command == "ang" {
                return (format!("{}°", parts.concat()), args.pos);
            }
        }
        if command != "num" {
            let (unit, unknown) = unit_to_math(args.group().unwrap_or(""));
            for name in unknown {
                self.warn(
                    parsed,
                    block,
                    offset,
                    DiagnosticCode::UnknownCommand,
                    format!("unknown unit `\\{name}`"),
                );
            }
            parts.push(unit);
        }
        (parts.join("\\,"), args.pos)
    }

    // -----------------------------------------------------------------------
    // Preamble
    // -----------------------------------------------------------------------

    /// Evaluates preamble text that the parser did not recognize as a directive.
    pub(crate) fn eval_preamble_text(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
    ) {
        let mut pos = 0usize;
        while let Some(rest) = source.get(pos..).filter(|r| !r.is_empty()) {
            let step = rest.find(['\\', '{', '%']).unwrap_or(rest.len());
            if step > 0 {
                pos += step;
                continue;
            }
            if rest.starts_with('%') {
                pos += rest.find('\n').map_or(rest.len(), |n| n + 1);
                continue;
            }
            if rest.starts_with('{') {
                pos += crate::macros::group_len(rest).unwrap_or(1);
                continue;
            }
            let mut args = ArgReader::new(rest);
            let Some(command) = args.control() else {
                pos += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
                continue;
            };
            let starred = args.star();
            let after_name = args.pos;
            if let Some(len) = self.eval_theorem_command(command, starred, &rest[after_name..]) {
                pos += after_name + len;
                continue;
            }
            if let Some((definition, len)) = parse_definition(rest, &self.macros) {
                self.apply_definition(parsed, block, block.range.start + pos, definition);
                pos += len;
                continue;
            }
            if command == "makeatletter" {
                // Package-writer code, which mostly redefines LaTeX internals.
                let len = rest.find("\\makeatother").unwrap_or(rest.len());
                if !rest["\\makeatletter".len()..len].trim().is_empty() {
                    self.warn_ignored_preamble(parsed, block, block.range.start + pos, command);
                }
                pos += len.max(after_name);
                continue;
            }
            if matches!(command, "setlength" | "addtolength" | "setcounter") {
                let _ = args.control();
            }
            while args.optional().is_some() || args.group().is_some() {}
            if matches!(
                command,
                "date"
                    | "geometry"
                    | "usepackage"
                    | "RequirePackage"
                    | "bibliographystyle"
                    | "addbibresource"
                    | "bibliography"
                    | "nocite"
                    | "setlength"
                    | "columnsep"
                    | "twocolumn"
                    | "onecolumn"
                    | "title"
                    | "author"
            ) {
                let end = if command == "columnsep" {
                    rest.find('\n').unwrap_or(rest.len())
                } else {
                    args.pos
                };
                self.eval_preamble_block(parsed, block, &rest[..end]);
                pos += end.max(after_name);
                continue;
            }
            if let Some(reason) = unsupported_layout_setting(command) {
                self.warn(
                    parsed,
                    block,
                    block.range.start + pos,
                    DiagnosticCode::Unsupported,
                    format!("`\\{command}`: {reason}"),
                );
            } else if !is_harmless_preamble_command(command) {
                self.warn_ignored_preamble(parsed, block, block.range.start + pos, command);
            }
            pos += args.pos;
        }
    }

    fn warn_ignored_preamble(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        command: &str,
    ) {
        self.warn(
            parsed,
            block,
            offset,
            DiagnosticCode::UnknownCommand,
            format!("preamble command `\\{command}` is ignored"),
        );
    }

    /// Handles `\newtheorem`, `\theoremstyle`, and `\numberwithin`, returning the length of their
    /// arguments, or `None` for other commands and missing arguments.
    pub(crate) fn eval_theorem_command(
        &mut self,
        command: &str,
        starred: bool,
        rest: &str,
    ) -> Option<usize> {
        let mut args = ArgReader::new(rest);
        match command {
            "theoremstyle" => {
                self.flow.theorem_style = match args.group()?.trim() {
                    "definition" => TheoremStyle::Definition,
                    "remark" => TheoremStyle::Remark,
                    _ => TheoremStyle::Plain,
                };
            }
            "numberwithin" => {
                let counter = args.group()?.trim().to_owned();
                let within = args.group()?.trim().to_owned();
                self.flow.counters.entry(counter).or_default().within = Some(within);
            }
            "newtheorem" => {
                let name = args.group()?.trim().to_owned();
                let shared = args.optional().map(|s| s.trim().to_owned());
                let title = args.group()?.trim().to_owned();
                let within = args.optional().map(|s| s.trim().to_owned());
                let counter = match shared {
                    _ if starred => None,
                    // A counter shared with a theorem that itself shares one.
                    Some(shared) => Some(
                        self.flow
                            .theorems
                            .get(&shared)
                            .and_then(|t| t.counter.clone())
                            .unwrap_or(shared),
                    ),
                    None => {
                        self.flow.counters.entry(name.clone()).or_default().within = within;
                        Some(name.clone())
                    }
                };
                self.flow.theorems.insert(
                    name,
                    TheoremDef {
                        title,
                        counter,
                        style: self.flow.theorem_style,
                    },
                );
            }
            _ => return None,
        }
        Some(args.pos)
    }

    /// Current number of a section-level counter or theorem.
    fn counter_number(&self, name: &str) -> String {
        let c = &self.counters;
        match name {
            "section" | "chapter" => c.section.to_string(),
            "subsection" => format!("{}.{}", c.section, c.subsection),
            "subsubsection" => format!("{}.{}.{}", c.section, c.subsection, c.subsubsection),
            _ => self.flow.counters.get(name).map_or_else(String::new, |s| {
                if s.parent.is_empty() {
                    s.value.to_string()
                } else {
                    format!("{}.{}", s.parent, s.value)
                }
            }),
        }
    }

    fn next_scoped_number(&mut self, name: &str) -> String {
        let within = self.flow.counters.get(name).and_then(|c| c.within.clone());
        let parent = within.map_or_else(String::new, |w| self.counter_number(&w));
        let counter = self.flow.counters.entry(name.to_owned()).or_default();
        if counter.parent != parent {
            counter.parent = parent;
            counter.value = 0;
        }
        counter.value += 1;
        self.counter_number(name)
    }

    pub(crate) fn next_equation_number(&mut self) -> String {
        self.counters.equation += 1;
        if self.flow.counters.contains_key("equation") {
            return self.next_scoped_number("equation");
        }
        self.counters.equation.to_string()
    }

    // -----------------------------------------------------------------------
    // Paragraphs
    // -----------------------------------------------------------------------

    fn paragraph_style(&self) -> TextStyle {
        self.flow
            .style
            .unwrap_or_else(|| TextStyle::body(self.config.base_font_size_pt))
    }

    pub(crate) fn eval_paragraph_block(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        depth: usize,
    ) {
        // The parser leaves blocks inside a paragraph when it meets them in a group, after
        // `\paragraph`, or behind a macro.
        let expanded = self.macros.expand_block_macros(source);
        let source = expanded.as_deref().unwrap_or(source);
        let has_blocks = ["\\begin{", "\\[", "$$"].iter().any(|m| source.contains(m));
        if has_blocks && self.flow.depth < MAX_FLOW_DEPTH {
            let trimmed = source.trim();
            if crate::macros::group_len(trimmed) == Some(trimmed.len()) {
                let offset = block.range.start + offset_in(source, trimmed) + 1;
                let inner = &trimmed[1..trimmed.len() - 1];
                self.scoped(|ctx| ctx.eval_body(parsed, block, inner, offset, depth));
                return;
            }
            let blocks = split_blocks(source);
            let is_split = blocks.len() > 1
                || blocks
                    .first()
                    .is_some_and(|b| b.kind != RawBlockKind::Paragraph);
            if is_split {
                self.eval_blocks(parsed, block, source, block.range.start, &blocks, depth);
                return;
            }
        }
        self.eval_paragraph(parsed, block, source);
    }

    /// Lowers a paragraph that holds only inline content.
    fn eval_paragraph(&mut self, parsed: &ParsedFile, block: &RawBlock, source: &str) {
        let style = self.paragraph_style();
        let pending = self.flow.pending.take();
        self.flow.paragraph_centered = self.flow.centered;

        // Reuse lowered atoms unless lowering has effects beyond the paragraph itself.
        let is_pure = pending.is_none()
            && ![
                "\\footnote",
                "\\label",
                "\\newcommand",
                "\\renewcommand",
                "\\providecommand",
                "\\def",
                "\\let",
                "\\newenvironment",
                "\\renewenvironment",
                "\\newtheorem",
                "\\theoremstyle",
                "\\numberwithin",
                "\\Declare",
                "\\centering",
                "\\bibliographystyle",
                "\\addbibresource",
            ]
            .iter()
            .any(|command| source.contains(command));
        let key = (
            block.span_id,
            block.content_hash,
            self.macros.fingerprint,
            style,
        );
        if is_pure && let Some(cached) = self.cache.entries.get_mut(&key) {
            cached.last_run = self.cache.run;
            self.cited_uses.extend(cached.cited_uses.iter().cloned());
            self.cite_all |= cached.cite_all;
            self.blocks.push(DocBlock::Paragraph {
                para: cached.para.clone(),
                centered: self.flow.centered,
            });
            let end_style = cached.end_style;
            self.set_paragraph_style(end_style);
            return;
        }

        let hang = pending.as_ref().and_then(|p| p.hang);
        let mut atoms = pending.map(|p| p.atoms).unwrap_or_default();
        let mut labels = Vec::new();
        let diagnostics_before = self.diagnostics.len();
        let cited_before = self.cited_uses.len();
        let outer_cite_all = std::mem::take(&mut self.cite_all);
        let end_style = self.lower_inline_text(
            parsed,
            block,
            source,
            block.range.start,
            style,
            &mut atoms,
            &mut labels,
            0,
        );
        let cite_all = self.cite_all;
        self.cite_all |= outer_cite_all;

        let para = HashedParagraph::new(block.span_id, atoms, labels);
        if is_pure && self.diagnostics.len() == diagnostics_before {
            self.cache.entries.insert(
                key,
                EvalCacheValue {
                    para: para.clone(),
                    end_style,
                    cited_uses: Arc::new(self.cited_uses[cited_before..].to_vec()),
                    cite_all,
                    last_run: self.cache.run,
                },
            );
        }
        self.push_paragraph(para, hang);
        self.set_paragraph_style(end_style);
    }

    fn set_paragraph_style(&mut self, style: TextStyle) {
        self.flow.style =
            (style != TextStyle::body(self.config.base_font_size_pt)).then_some(style);
    }

    fn push_paragraph(&mut self, para: HashedParagraph, hang: Option<f64>) {
        if let Some(hang) = hang {
            self.blocks.push(DocBlock::ListItem { para, hang });
        } else {
            self.blocks.push(DocBlock::Paragraph {
                para,
                centered: self.flow.paragraph_centered,
            });
        }
    }

    /// Emits a list label or heading on its own line if no paragraph followed it.
    pub(crate) fn flush_pending(&mut self, span: SpanId) {
        if let Some(pending) = self.flow.pending.take() {
            self.flow.paragraph_centered = false;
            let para = HashedParagraph::new(span, pending.atoms, Vec::new());
            self.push_paragraph(para, pending.hang);
        }
    }

    // -----------------------------------------------------------------------
    // Environments
    // -----------------------------------------------------------------------

    /// Runs `f` and restores the style and alignment that it may change.
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let style = self.flow.style;
        let centered = self.flow.centered;
        f(self);
        self.flow.style = style;
        self.flow.centered = centered;
    }

    /// Splits `source`, which starts at `offset` in the file, into blocks and evaluates them.
    fn eval_body(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        offset: usize,
        depth: usize,
    ) {
        let expanded = self.macros.expand_block_macros(source);
        let source = expanded.as_deref().unwrap_or(source);
        let blocks = split_blocks(source);
        self.eval_blocks(parsed, block, source, offset, &blocks, depth);
    }

    fn eval_blocks(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        offset: usize,
        blocks: &[ExtractedBlock],
        depth: usize,
    ) {
        if self.flow.depth >= MAX_FLOW_DEPTH {
            self.warn(
                parsed,
                block,
                offset,
                DiagnosticCode::Unsupported,
                format!("environments nested more than {MAX_FLOW_DEPTH} deep are not drawn"),
            );
            return;
        }
        self.flow.depth += 1;
        for part in blocks {
            let slice = source
                .get(part.range.start..part.range.end)
                .unwrap_or_default();
            let start = offset + part.range.start;
            let end = offset + part.range.end;
            let child = RawBlock {
                kind: part.kind,
                in_document_body: true,
                range: ByteRange { start, end },
                content_hash: part.content_hash,
                span_id: block.span_for_offset(start),
                line_spans: block
                    .line_spans
                    .iter()
                    .filter(|(line, _)| line.end >= start && line.start <= end)
                    .copied()
                    .collect(),
            };
            self.eval_block_slice(parsed, &child, slice, depth);
        }
        self.flow.depth -= 1;
    }

    pub(crate) fn eval_environment_block(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        depth: usize,
    ) {
        let trimmed = source.trim();
        let start = block.range.start + offset_in(source, trimmed);
        let Some((name, option, body, body_start)) = strip_environment_with_opt(trimmed) else {
            // Malformed environment: degrade gracefully to a paragraph.
            self.eval_paragraph(parsed, block, source);
            return;
        };
        let body_offset = start + body_start;
        // The same body with the bracket that follows `\begin{...}`, for environments without
        // options.
        let plain_start = "\\begin{}".len() + trimmed["\\begin{".len()..].find('}').unwrap_or(0);
        let plain_offset = start + plain_start;
        let plain_body = trimmed
            .get(plain_start..body_start + body.len())
            .unwrap_or(body);

        if let Some(def) = self.macros.environment(name).cloned() {
            self.scoped(|ctx| {
                ctx.eval_user_environment(parsed, block, &def, plain_body, plain_offset, depth);
            });
            return;
        }
        if let Some(theorem) = self.flow.theorems.get(name).cloned() {
            self.scoped(|ctx| {
                ctx.eval_theorem(parsed, block, &theorem, option, body, body_offset, depth);
            });
            return;
        }
        if name != "comment" {
            self.flush_pending(block.span_id);
        }
        if let Some(what) = undrawable_environment(name) {
            let mut atoms = Vec::new();
            self.push_placeholder(parsed, block, start, what, &mut atoms);
            self.flow.paragraph_centered = self.flow.centered;
            self.push_paragraph(HashedParagraph::new(block.span_id, atoms, Vec::new()), None);
            return;
        }

        match name {
            "comment" => {}
            "verbatim" | "verbatim*" | "Verbatim" | "lstlisting" | "minted" => {
                let code = if name == "minted" {
                    let mut args = ArgReader::new(body);
                    let _ = args.group();
                    args.rest()
                } else {
                    body
                };
                self.blocks.push(DocBlock::Verbatim {
                    lines: Arc::new(code.trim_matches('\n').lines().map(str::to_owned).collect()),
                    span_id: block.span_id,
                    content_hash: block.content_hash,
                });
            }
            "abstract" => self.eval_abstract(parsed, block, plain_body, plain_offset),
            "quote" | "quotation" | "verse" => {
                let first = self.blocks.len();
                self.scoped(|ctx| {
                    let mut style = ctx.paragraph_style();
                    style.size_dp = (f64::from(style.size_dp) * 0.96).round() as u32;
                    ctx.flow.style = Some(style);
                    ctx.eval_body(parsed, block, plain_body, plain_offset, depth);
                });
                self.inset_blocks(first, None, 18.0, 18.0, None);
            }
            "itemize" | "enumerate" | "description" => {
                let kind = match name {
                    "itemize" => ListKind::Itemize,
                    "enumerate" => ListKind::Enumerate,
                    _ => ListKind::Description,
                };
                self.scoped(|ctx| {
                    ctx.eval_list(parsed, block, kind, option, body, body_offset, depth);
                });
            }
            "proof" => self.scoped(|ctx| {
                ctx.eval_proof(parsed, block, option, body, body_offset, depth);
            }),
            "thebibliography" => {
                self.eval_bibliography_environment(parsed, block, body, body_offset);
            }
            "minipage" => self.eval_minipage(parsed, block, plain_body, plain_offset, depth),
            _ if TABLE_ENVIRONMENTS.contains(&name) => {
                let content = table_content(name, body);
                let offset = body_offset + offset_in(body, content);
                let table = self.parse_tabular_data(parsed, block, content, offset);
                self.blocks.push(DocBlock::Tabular(table));
            }
            "figure" | "figure*" | "wrapfigure" => {
                let placement = FloatPlacement::parse(option);
                self.eval_figure(
                    parsed,
                    block,
                    body,
                    body_offset,
                    name == "figure*",
                    placement,
                );
            }
            "table" | "table*" => {
                let placement = FloatPlacement::parse(option);
                self.eval_table_float(
                    parsed,
                    block,
                    body,
                    body_offset,
                    name == "table*",
                    placement,
                );
            }
            "center" | "flushleft" | "flushright" => self.scoped(|ctx| {
                ctx.flow.centered = name == "center";
                if name == "flushright" {
                    ctx.flow.pending = Some(Pending {
                        atoms: vec![InlineAtom::Fill],
                        hang: None,
                    });
                }
                ctx.eval_body(parsed, block, plain_body, plain_offset, depth);
                ctx.flow.pending = None;
            }),
            "equation" | "equation*" | "align" | "align*" | "gather" | "gather*" | "eqnarray"
            | "eqnarray*" | "multline" | "multline*" | "flalign" | "flalign*" | "alignat"
            | "alignat*" | "displaymath" | "matrix" | "pmatrix" | "bmatrix" | "Bmatrix"
            | "vmatrix" | "Vmatrix" | "smallmatrix" | "cases" => {
                self.eval_display_math_block(parsed, block, trimmed);
            }
            _ => {
                let mut args = ArgReader::new(plain_body);
                match name {
                    "subequations" => self.warn(
                        parsed,
                        block,
                        start,
                        DiagnosticCode::Unsupported,
                        "environment `subequations` is not supported; equations are numbered sequentially".to_owned(),
                    ),
                    "small" | "footnotesize" | "singlespace" | "doublespace"
                    | "onehalfspace" | "sloppypar" | "titlepage" | "landscape" | "appendices" => {}
                    "spacing" => {
                        let _ = args.group();
                    }
                    _ => self.warn(
                        parsed,
                        block,
                        start,
                        DiagnosticCode::Unsupported,
                        format!("unknown environment `{name}`; its content is set as plain text"),
                    ),
                }
                let rest = args.rest();
                let offset = plain_offset + args.pos;
                self.scoped(|ctx| ctx.eval_body(parsed, block, rest, offset, depth));
            }
        }
    }

    /// Moves the blocks from `first` on into a narrower column. The block `except`, a list item
    /// that indents its own text, stays where it is.
    fn inset_blocks(
        &mut self,
        first: usize,
        except: Option<usize>,
        left: f64,
        right: f64,
        width: Option<TableDim>,
    ) {
        for (index, slot) in self.blocks.iter_mut().enumerate().skip(first) {
            let is_flow = !matches!(
                slot,
                DocBlock::Float(_)
                    | DocBlock::PageBreak { .. }
                    | DocBlock::SetColumns { .. }
                    | DocBlock::SetColumnSep(_)
                    | DocBlock::Balance
                    | DocBlock::Bibliography { .. }
            );
            if is_flow && Some(index) != except {
                let block = std::mem::replace(slot, DocBlock::Balance);
                *slot = DocBlock::Inset {
                    left,
                    right,
                    width,
                    block: Box::new(block),
                };
            }
        }
    }

    fn eval_user_environment(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        def: &EnvDef,
        body: &str,
        body_offset: usize,
        depth: usize,
    ) {
        let (args, consumed) = read_arguments(def.argc, def.default_opt.as_deref(), body);
        let begin = substitute(&def.begin, &args);
        let end = substitute(&def.end, &args);
        let source = format!("{begin}\n{}\n{end}", &body[consumed..]);
        // The body keeps its place in the file; `begin` and `end` land on the lines around it.
        let offset = (body_offset + consumed).saturating_sub(begin.len() + 1);
        self.eval_body(parsed, block, &source, offset, depth);
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_list(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        kind: ListKind,
        option: Option<&str>,
        body: &str,
        body_offset: usize,
        depth: usize,
    ) {
        let base = f64::from(self.config.base_font_size_pt);
        let hang = match self.flow.lists.len() {
            0 => base * 2.5,
            1 => base * 2.2,
            2 => base * 1.87,
            _ => base * 1.7,
        };
        let level = self.flow.lists.iter().filter(|k| **k == kind).count();
        let numbering = EnumLabel::parse(option, level);
        let bullet = option
            .map(split_options)
            .unwrap_or_default()
            .into_iter()
            .find_map(|o| o.split_once('=').filter(|(key, _)| key.trim() == "label"))
            .map_or_else(
                || ["•", "–", "∗", "·"][level.min(3)].to_owned(),
                |(_, value)| strip_braces(value.trim()).to_owned(),
            );
        let outer_reference = self.counters.last_label_num.clone();
        if self.flow.enum_values.len() <= level {
            self.flow.enum_values.resize(level + 1, 0);
        }
        let mut value = if numbering.resume {
            self.flow.enum_values[level]
        } else {
            numbering.start.saturating_sub(1)
        };
        self.flow.lists.push(kind);

        for item in split_items(body, "item") {
            let item_offset = body_offset + item.start;
            let span = block.span_for_offset(item_offset);
            let mut label_style = self.paragraph_style();
            label_style.italic = false;
            let label = match (kind, item.label) {
                (ListKind::Description, label) => {
                    label_style.bold = true;
                    label.unwrap_or_default().to_owned()
                }
                (_, Some(label)) => label.to_owned(),
                (ListKind::Itemize, None) => bullet.clone(),
                (ListKind::Enumerate, None) => {
                    value = value.saturating_add(1);
                    let mut reference = numbering.reference(value);
                    if !numbering.custom {
                        reference.insert_str(0, &self.flow.enum_references.concat());
                    }
                    self.counters.last_label_num = reference;
                    numbering.label(value)
                }
            };
            let label_offset = item
                .label
                .map_or(item_offset, |l| body_offset + offset_in(body, l));
            let mut atoms = Vec::new();
            self.lower_inline_text(
                parsed,
                block,
                &label,
                label_offset,
                label_style,
                &mut atoms,
                &mut Vec::new(),
                0,
            );
            atoms.push(InlineAtom::LabelEnd {
                right_aligned: kind != ListKind::Description,
            });

            let first = self.blocks.len();
            self.flow.pending = Some(Pending {
                atoms,
                hang: Some(hang),
            });
            if kind == ListKind::Enumerate {
                let own = numbering.reference(value);
                self.flow.enum_references.push(own);
            }
            self.scoped(|ctx| {
                let offset = body_offset + item.text_start;
                ctx.eval_body(parsed, block, item.text, offset, depth);
            });
            self.flush_pending(span);
            if kind == ListKind::Enumerate {
                self.flow.enum_references.pop();
            }
            // Nested items come after this item's own label.
            let own_label = (first..self.blocks.len())
                .find(|&i| matches!(self.blocks[i], DocBlock::ListItem { .. }));
            self.inset_blocks(first, own_label, hang, 0.0, None);
        }

        self.flow.lists.pop();
        self.flow.enum_values[level] = value;
        self.counters.last_label_num = outer_reference;
    }

    /// Starts the next paragraph with a run-in heading.
    fn set_run_in_heading(&mut self, atoms: Vec<InlineAtom>, span: SpanId) {
        // A theorem right after `\item` continues the line of the label.
        let (mut all, hang) = match self.flow.pending.take() {
            Some(pending) => (pending.atoms, pending.hang),
            None => (Vec::new(), None),
        };
        all.extend(atoms);
        all.push(InlineAtom::Text {
            text: "  ".to_owned(),
            style: self.paragraph_style(),
            span,
        });
        self.flow.pending = Some(Pending { atoms: all, hang });
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_theorem(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        theorem: &TheoremDef,
        note: Option<&str>,
        body: &str,
        body_offset: usize,
        depth: usize,
    ) {
        let outer_reference = self.counters.last_label_num.clone();
        let mut heading = theorem.title.clone();
        if let Some(counter) = &theorem.counter {
            let number = self.next_scoped_number(counter);
            heading = format!("{heading} {number}");
            self.counters.last_label_num = number;
        }
        let normal = TextStyle {
            italic: false,
            bold: false,
            ..self.paragraph_style()
        };
        let head_style = match theorem.style {
            TheoremStyle::Remark => TextStyle {
                italic: true,
                ..normal
            },
            _ => TextStyle {
                bold: true,
                ..normal
            },
        };

        let mut atoms = Vec::new();
        let mut labels: Vec<LabelDef> = Vec::new();
        let mut lower = |ctx: &mut Self, text: &str, offset: usize, style: TextStyle| {
            ctx.lower_inline_text(
                parsed,
                block,
                text,
                offset,
                style,
                &mut atoms,
                &mut labels,
                0,
            );
        };
        let start = block.range.start;
        lower(self, &heading, start, head_style);
        if let Some(note) = note {
            let offset = body_offset.saturating_sub(note.len() + 1);
            lower(self, " (", start, normal);
            lower(self, note, offset, normal);
            lower(self, ")", start, normal);
        }
        if self.flow.theorem_heads_end_with_period {
            lower(self, ".", start, head_style);
        }
        self.set_run_in_heading(atoms, block.span_id);

        self.flow.style = Some(TextStyle {
            italic: theorem.style == TheoremStyle::Plain,
            ..normal
        });
        self.flow.centered = false;
        self.eval_body(parsed, block, body, body_offset, depth);
        self.flush_pending(block.span_id);
        self.counters.last_label_num = outer_reference;
    }

    fn eval_proof(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        title: Option<&str>,
        body: &str,
        body_offset: usize,
        depth: usize,
    ) {
        let normal = TextStyle {
            italic: false,
            bold: false,
            ..self.paragraph_style()
        };
        let mut atoms = Vec::new();
        self.lower_inline_text(
            parsed,
            block,
            &format!("{}.", title.unwrap_or("Proof")),
            block.range.start,
            TextStyle {
                italic: true,
                ..normal
            },
            &mut atoms,
            &mut Vec::new(),
            0,
        );
        self.set_run_in_heading(atoms, block.span_id);
        self.flow.style = Some(normal);
        self.flow.centered = false;
        let first = self.blocks.len();
        self.eval_body(parsed, block, body, body_offset, depth);
        self.flush_pending(block.span_id);

        let qed = [
            InlineAtom::Text {
                text: " ".to_owned(),
                style: normal,
                span: block.span_id,
            },
            InlineAtom::Fill,
            InlineAtom::Text {
                text: "□".to_owned(),
                style: normal,
                span: block.span_id,
            },
        ];
        let last = self.blocks.len().checked_sub(1).filter(|&i| i >= first);
        match last.and_then(|i| self.blocks.get_mut(i)) {
            Some(DocBlock::Paragraph { para, .. } | DocBlock::ListItem { para, .. }) => {
                let mut atoms = (*para.atoms).clone();
                atoms.extend(qed);
                *para = HashedParagraph::new(para.span_id, atoms, (*para.labels).clone());
            }
            _ => {
                let para = HashedParagraph::new(block.span_id, qed.to_vec(), Vec::new());
                self.blocks.push(DocBlock::Paragraph {
                    para,
                    centered: false,
                });
            }
        }
    }

    fn eval_bibliography_environment(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        body: &str,
        body_offset: usize,
    ) {
        let style = TextStyle::body(self.config.base_font_size_pt);
        let mut entries = Vec::new();
        for (index, item) in split_items(body, "bibitem").into_iter().enumerate() {
            let mut args = ArgReader::new(item.text);
            let key = args.group().unwrap_or("").trim().to_lowercase();
            let label = match item.label {
                Some(label) => self.plain_text(parsed, block, label),
                None => (index + 1).to_string(),
            };
            let offset = body_offset + item.text_start + args.pos;
            let text = args.rest().trim_start();
            let offset = offset + (args.rest().len() - text.len());
            let mut atoms = Vec::new();
            let mut labels = Vec::new();
            self.lower_inline_text(
                parsed,
                block,
                text.trim_end(),
                offset,
                style,
                &mut atoms,
                &mut labels,
                0,
            );
            self.flow.bib_items.push((key.clone(), label.clone()));
            entries.push(BibEntryBlock {
                key_lower: key,
                label,
                para: HashedParagraph::new(block.span_for_offset(offset), atoms, labels),
            });
        }
        self.has_bibliography = true;
        self.blocks.push(DocBlock::Bibliography {
            title: "References".to_owned(),
            span_id: block.span_id,
            entries: Arc::new(entries),
        });
    }

    fn eval_minipage(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        source: &str,
        offset: usize,
        depth: usize,
    ) {
        let mut args = ArgReader::new(source);
        while args.optional().is_some() {}
        let width = args
            .group()
            .and_then(|w| parse_table_dim(w, self.config.base_font_size_pt));
        if !matches!(width, Some(TableDim::FracBp(9_000..))) {
            self.warn(
                parsed,
                block,
                block.range.start,
                DiagnosticCode::Unsupported,
                "`minipage` is set below the text before it, not beside it".to_owned(),
            );
        }
        let first = self.blocks.len();
        self.scoped(|ctx| {
            ctx.eval_body(parsed, block, args.rest(), offset + args.pos, depth);
        });
        self.inset_blocks(first, None, 0.0, 0.0, width);
    }

    // -----------------------------------------------------------------------
    // Environments inside a line
    // -----------------------------------------------------------------------

    /// Adds a framed note for content that cannot be drawn, and reports it.
    pub(crate) fn push_placeholder(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        offset: usize,
        what: &str,
        atoms: &mut Vec<InlineAtom>,
    ) {
        self.warn(
            parsed,
            block,
            offset,
            DiagnosticCode::Unsupported,
            format!("{what} not drawn: the built-in backend shows a placeholder instead"),
        );
        atoms.push(InlineAtom::Placeholder {
            text: format!("{what} (not drawn)"),
            style: TextStyle {
                color: [110, 110, 110, 255],
                ..TextStyle::body(self.config.base_font_size_pt * 0.9)
            },
            span: block.span_for_offset(offset),
        });
    }

    /// Lowers an environment met inside a line, a table cell, or a figure, returning its length.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_inline_environment(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        rest: &str,
        offset: usize,
        style: TextStyle,
        atoms: &mut Vec<InlineAtom>,
        labels: &mut Vec<LabelDef>,
        macro_depth: usize,
    ) -> usize {
        let Some(len) = environment_len(rest) else {
            return "\\begin".len();
        };
        let Some((name, _, body, body_start)) = strip_environment_with_opt(&rest[..len]) else {
            return len;
        };
        if let Some(what) = undrawable_environment(name) {
            self.push_placeholder(parsed, block, offset, what, atoms);
            return len;
        }
        let mut args = ArgReader::new(body);
        match name {
            "center" | "comment" | "small" | "footnotesize" => {}
            "math" | "equation" | "equation*" | "displaymath" => {
                let span = block.span_for_offset(offset);
                let atom = self.math_atom(parsed, block, body, offset + body_start, style, span);
                atoms.push(atom);
                return len;
            }
            _ => {
                if matches!(name, "minipage" | "subfigure" | "subtable") {
                    while args.optional().is_some() || args.group().is_some() {}
                }
                self.warn(
                    parsed,
                    block,
                    offset,
                    DiagnosticCode::Unsupported,
                    format!("`{name}` inside other content is set as plain text"),
                );
            }
        }
        if name != "comment" && macro_depth < MAX_FLOW_DEPTH {
            self.lower_inline_text(
                parsed,
                block,
                args.rest(),
                offset + body_start + args.pos,
                style,
                atoms,
                labels,
                macro_depth + 1,
            );
        }
        len
    }
}

/// Splits LaTeX source into blocks with the pure-Rust parser.
fn split_blocks(source: &str) -> Vec<ExtractedBlock> {
    PureSyntaxTree::parse_document(source).extract_blocks(source)
}
