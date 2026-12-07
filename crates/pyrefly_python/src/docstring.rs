/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::collections::HashMap;

use ruff_python_ast::Expr;
use ruff_python_ast::Stmt;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use ruff_text_size::TextRange;

use crate::module::Module;

const STRING_LITERAL_PATTERNS: [(&str, &str); 8] = [
    ("\"\"\"", "\"\"\""),  // Multiline double quotes
    ("\'\'\'", "\'\'\'"),  // Multiline single quotes
    ("r\"\"\"", "\"\"\""), // Raw multiline double quotes
    ("r\'\'\'", "\'\'\'"), // Raw multiline single quotes
    ("\'", "\'"),          // Single quotes
    ("r\'", "\'"),         // Raw single quotes
    ("\"", "\""),          // Double quotes
    ("r\"", "\""),         // Raw double quotes
];

fn strip_literal_quotes<'a>(mut text: &'a str) -> &'a str {
    for (prefix, suffix) in STRING_LITERAL_PATTERNS {
        if let Some(x) = text.strip_prefix(prefix)
            && let Some(x) = x.strip_suffix(suffix)
        {
            text = x;
            break;
        }
    }
    text
}

#[derive(Debug, Clone)]
pub struct Docstring(pub TextRange, pub Module);

impl Docstring {
    pub fn range_from_stmts(xs: &[Stmt]) -> Option<TextRange> {
        if let Some(stmt) = xs.first()
            && let Stmt::Expr(expr_stmt) = stmt
            && let Expr::StringLiteral(_) = &*expr_stmt.value
        {
            return Some(stmt.range());
        }
        None
    }

    /// Clean a string literal ("""...""") and turn it into a docstring.
    pub fn clean(docstring: &str) -> String {
        let result = normalize_literal(docstring);
        let lines: Vec<&str> = result.lines().collect();

        if lines.is_empty() {
            return String::new();
        }

        // Remove the shortest amount of whitespace from the beginning of each line
        let min_indent = minimal_indentation(lines.iter().skip(1).copied());

        format_docstring_lines(&lines, min_indent)
    }

    /// Resolve the docstring to a string. This involves parsing the file to get the contents of the docstring and then cleaning it.
    pub fn resolve(&self) -> String {
        Self::clean(self.1.code_at(self.0))
    }

    /// Whether the literal contains non-whitespace text, before Markdown rendering.
    ///
    /// `resolve` turns leftover spaces into `&nbsp;`, so a whitespace-only
    /// docstring looks nonempty after rendering.
    pub fn has_content(&self) -> bool {
        !normalize_literal(self.1.code_at(self.0)).trim().is_empty()
    }
}

/// The source ranges that document a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocRanges(DocRangesRepr);

/// Few definitions document parameters with `Doc`, so those ranges are boxed to keep
/// `DocRanges` small.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DocRangesRepr {
    Docstring(Option<TextRange>),
    WithParameters(Box<DocRangesWithParameters>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DocRangesWithParameters {
    docstring: Option<TextRange>,
    parameters: Box<[(Name, TextRange)]>,
}

impl Default for DocRanges {
    fn default() -> Self {
        Self::of_docstring(None)
    }
}

impl DocRanges {
    /// The documentation of a definition that has only a docstring, such as a module or an
    /// attribute.
    pub fn of_docstring(docstring: Option<TextRange>) -> Self {
        Self(DocRangesRepr::Docstring(docstring))
    }

    /// The documentation of a function with the given docstring and the `Doc` string range of
    /// each documented parameter.
    pub fn new(docstring: Option<TextRange>, parameters: Box<[(Name, TextRange)]>) -> Self {
        if parameters.is_empty() {
            Self::of_docstring(docstring)
        } else {
            Self(DocRangesRepr::WithParameters(Box::new(
                DocRangesWithParameters {
                    docstring,
                    parameters,
                },
            )))
        }
    }

    pub fn docstring(&self) -> Option<TextRange> {
        match &self.0 {
            DocRangesRepr::Docstring(docstring) => *docstring,
            DocRangesRepr::WithParameters(x) => x.docstring,
        }
    }

    /// The range of the `Doc` string literal that documents each parameter.
    pub fn parameters(&self) -> &[(Name, TextRange)] {
        match &self.0 {
            DocRangesRepr::Docstring(_) => &[],
            DocRangesRepr::WithParameters(x) => &x.parameters,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.docstring().is_none() && self.parameters().is_empty()
    }

    /// The `Doc` text of each documented parameter, read from `module`, which defines it.
    pub fn parameter_docs<'a>(
        &'a self,
        module: &'a Module,
    ) -> impl Iterator<Item = (String, String)> + 'a {
        self.parameters().iter().filter_map(|(name, range)| {
            Some((
                name.to_string(),
                clean_annotated_doc(module.code_at(*range))?,
            ))
        })
    }
}

/// The documentation text of a `Doc("...")` string literal, given its source: the string
/// without its quotes, dedented, without surrounding blank lines. `None` if the text is blank.
pub fn clean_annotated_doc(literal: &str) -> Option<String> {
    dedent_block_preserving_layout(&normalize_literal(literal)).map(|doc| doc.trim().to_owned())
}

/// Render cleaned docstring lines into markdown, adding fences for code blocks.
fn format_docstring_lines(lines: &[&str], min_indent: usize) -> String {
    let mut state = DocstringRenderState::new(false);
    let dedented: Vec<&str> = lines
        .iter()
        .enumerate()
        .map(|(idx, line)| dedent_docstring_line(line, min_indent, idx == 0))
        .collect();
    let mut idx = 0usize;
    while idx < lines.len() {
        let is_first = idx == 0;
        let base_line = dedented[idx];
        let trimmed = base_line.trim_start();
        if state.code_block.is_none()
            && !trimmed.is_empty()
            && strip_literal_block_marker(base_line).is_none()
            && let Some((header, kind)) = parse_google_section_header(trimmed)
        {
            let section_indent = if is_first {
                0
            } else {
                leading_space_count(base_line)
            };
            let end = google_section_end(&dedented, idx, section_indent);
            state.output.push(format!("**{header}:**"));
            render_google_section(&dedented[idx + 1..end], kind, &mut state);
            idx = end;
            continue;
        }
        state.handle_line(lines[idx], is_first, min_indent);
        idx += 1;
    }
    state.finish()
}

fn render_google_section(
    section_lines: &[&str],
    kind: GoogleSectionKind,
    state: &mut DocstringRenderState,
) {
    let body_indent = section_lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| leading_space_count(l))
        .unwrap_or(0);
    for item in parse_google_section_items(section_lines, kind) {
        match item {
            GoogleSectionItem::Line(line) => {
                // `is_first = false` so `strip_leading_spaces(line, body_indent)` dedents the section body.
                state.handle_line(line, false, body_indent);
            }
            GoogleSectionItem::Field {
                entry,
                body,
                trailing_blanks,
            } => {
                let (desc, starts_literal_block) = match strip_literal_block_marker(entry.desc) {
                    Some(updated) => (updated, true),
                    None => (entry.desc.to_owned(), false),
                };
                let mut header = match entry.ty {
                    Some(ty) => format!("- **`{}`** (`{ty}`):", entry.name),
                    None => format!("- **`{}`**:", entry.name),
                };
                if !desc.is_empty() {
                    header.push(' ');
                    header.push_str(&desc);
                }
                state.output.push(header);
                if !body.is_empty() {
                    let body_min_indent = minimal_indentation(body.iter().copied());
                    let first_indent = body
                        .iter()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| leading_space_count(l).saturating_sub(body_min_indent))
                        .unwrap_or(0);
                    let rendered = if starts_literal_block && first_indent == 0 {
                        let mut out = Vec::new();
                        let mut opened = false;
                        for line in &body {
                            if !opened && line.trim().is_empty() {
                                out.push(String::new());
                                continue;
                            }
                            if !opened {
                                out.push("```".to_owned());
                                opened = true;
                            }
                            out.push(strip_code_indent(line, body_min_indent));
                        }
                        if opened {
                            out.push("```".to_owned());
                        }
                        out
                    } else {
                        let mut inner = DocstringRenderState::new(true);
                        if starts_literal_block {
                            inner.pending_literal_block = true;
                            inner.pending_literal_block_indent = body_min_indent;
                        }
                        for line in &body {
                            inner.handle_line(line, false, body_min_indent);
                        }
                        inner.finish_lines()
                    };
                    for rendered_line in rendered {
                        if rendered_line.is_empty() {
                            state.output.push(String::new());
                        } else {
                            state.output.push(format!("  {rendered_line}"));
                        }
                    }
                }
                for _ in 0..trailing_blanks {
                    state.output.push(String::new());
                }
            }
        }
    }
}

struct DocstringRenderState {
    output: Vec<String>,
    pending_literal_block: bool,
    pending_literal_block_indent: usize,
    code_block: Option<CodeBlockKind>,
    code_block_indent: usize,
    literal_block_marker_indent: usize,
    fence_backticks: usize,
    preserve_leading_spaces: bool,
}

impl DocstringRenderState {
    /// Start a new rendering state for cleaned docstrings.
    fn new(preserve_leading_spaces: bool) -> Self {
        Self {
            output: Vec::new(),
            pending_literal_block: false,
            pending_literal_block_indent: 0,
            code_block: None,
            code_block_indent: 0,
            literal_block_marker_indent: 0,
            fence_backticks: 0,
            preserve_leading_spaces,
        }
    }

    /// Process one normalized docstring line, updating fence state and output.
    fn handle_line(&mut self, line: &str, is_first: bool, min_indent: usize) {
        let raw_leading_spaces = leading_space_count(line);
        let mut current = dedent_docstring_line(line, min_indent, is_first).to_owned();

        // Inside a fenced code block, a line ending in `::` is code, not a literal-block marker.
        let saw_literal_marker = self.code_block != Some(CodeBlockKind::Fenced)
            && self.apply_literal_block_marker(&mut current, raw_leading_spaces);

        let trimmed_start = current.trim_start();
        let is_blank = trimmed_start.is_empty();
        let is_doctest_prompt = is_doctest_prompt(trimmed_start);
        let leading_spaces = leading_space_count(&current);

        if self.write_code_block_line(is_blank, is_doctest_prompt, raw_leading_spaces, &current) {
            return;
        }

        if self.maybe_start_code_block(
            is_blank,
            is_doctest_prompt,
            raw_leading_spaces,
            leading_spaces,
            &current,
            saw_literal_marker,
        ) {
            return;
        }

        let formatted = if self.preserve_leading_spaces {
            strip_blockquote_prefix(&current, is_doctest_prompt).to_owned()
        } else {
            format_non_code_line(&current, is_doctest_prompt)
        };
        self.output.push(formatted);
    }

    /// Record a literal-block marker and normalize the line if needed.
    fn apply_literal_block_marker(
        &mut self,
        current: &mut String,
        raw_leading_spaces: usize,
    ) -> bool {
        if let Some(updated) = strip_literal_block_marker(current) {
            *current = updated;
            self.pending_literal_block = true;
            self.pending_literal_block_indent = raw_leading_spaces;
            return true;
        }
        false
    }

    /// Write this line as part of the open code block, if there is one.
    ///
    /// Returns true if the line has been written. Returns false if no code block is open, or if
    /// this line ends a doctest or literal block. Those blocks end at the first line that is not
    /// part of them, so the caller still has to render that line. A fenced block ends at its own
    /// closing fence, which is written here.
    fn write_code_block_line(
        &mut self,
        is_blank: bool,
        is_doctest_prompt: bool,
        raw_leading_spaces: usize,
        current: &str,
    ) -> bool {
        let Some(kind) = self.code_block else {
            return false;
        };

        match kind {
            CodeBlockKind::Doctest => {
                if !is_blank && !is_doctest_prompt {
                    self.output.push("```".to_owned());
                    self.code_block = None;
                    false
                } else {
                    self.output
                        .push(strip_code_indent(current, self.code_block_indent));
                    true
                }
            }
            CodeBlockKind::Literal => {
                if !is_blank && raw_leading_spaces <= self.literal_block_marker_indent {
                    self.output.push("```".to_owned());
                    self.code_block = None;
                    false
                } else {
                    self.output
                        .push(strip_code_indent(current, self.code_block_indent));
                    true
                }
            }
            CodeBlockKind::Fenced => {
                if is_closing_code_fence(current, self.fence_backticks) {
                    self.code_block = None;
                    self.output.push(current.trim_start().to_owned());
                } else {
                    self.output
                        .push(strip_code_indent(current, self.code_block_indent));
                }
                true
            }
        }
    }

    /// Open a doctest or literal-block fence when the line starts one.
    fn maybe_start_code_block(
        &mut self,
        is_blank: bool,
        is_doctest_prompt: bool,
        raw_leading_spaces: usize,
        leading_spaces: usize,
        current: &str,
        saw_literal_marker: bool,
    ) -> bool {
        if is_doctest_prompt {
            self.code_block = Some(CodeBlockKind::Doctest);
            self.code_block_indent = leading_spaces;
            self.output.push("```python".to_owned());
            self.output
                .push(strip_code_indent(current, self.code_block_indent));
            self.pending_literal_block = false;
            return true;
        }

        if self.pending_literal_block
            && !is_blank
            && raw_leading_spaces > self.pending_literal_block_indent
        {
            self.code_block = Some(CodeBlockKind::Literal);
            self.code_block_indent = leading_spaces;
            self.literal_block_marker_indent = self.pending_literal_block_indent;
            self.output.push("```".to_owned());
            self.output
                .push(strip_code_indent(current, self.code_block_indent));
            self.pending_literal_block = false;
            return true;
        }

        if let Some(backticks) = code_fence_opening(current) {
            self.code_block = Some(CodeBlockKind::Fenced);
            self.code_block_indent = leading_spaces;
            self.fence_backticks = backticks;
            self.output.push(current.trim_start().to_owned());
            self.pending_literal_block = false;
            return true;
        }

        if self.pending_literal_block
            && !is_blank
            && raw_leading_spaces <= self.pending_literal_block_indent
            && !saw_literal_marker
        {
            self.pending_literal_block = false;
        }

        false
    }

    /// Close any open fences and return the rendered lines.
    fn finish_lines(mut self) -> Vec<String> {
        match self.code_block {
            Some(CodeBlockKind::Fenced) => self.output.push("`".repeat(self.fence_backticks)),
            Some(CodeBlockKind::Doctest | CodeBlockKind::Literal) => {
                self.output.push("```".to_owned())
            }
            None => {}
        }
        self.output
    }

    /// Close any open fences and join output lines with markdown line breaks.
    fn finish(self) -> String {
        // Note: markdown doesn't break on just `\n`
        self.finish_lines().join("  \n")
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum GoogleSectionKind {
    Fields,
    Returns,
    Prose,
}

#[derive(Clone)]
struct GoogleFieldEntry<'a> {
    name: &'a str,
    ty: Option<&'a str>,
    desc: &'a str,
}

#[derive(Clone)]
enum GoogleSectionItem<'a> {
    Field {
        entry: GoogleFieldEntry<'a>,
        body: Vec<&'a str>,
        trailing_blanks: usize,
    },
    Line(&'a str),
}

/// Split the lines of a single Google-style section into field entries (with their indented body
/// lines) and standalone lines. Code fences are tracked wherever they open, so lines inside a
/// fenced block are never mistaken for field entries.
fn parse_google_section_items<'a>(
    lines: &[&'a str],
    kind: GoogleSectionKind,
) -> Vec<GoogleSectionItem<'a>> {
    let mut items: Vec<GoogleSectionItem<'a>> = Vec::new();
    let Some(body_indent) = lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| leading_space_count(l))
    else {
        return lines.iter().map(|l| GoogleSectionItem::Line(l)).collect();
    };
    let mut fence_backticks: Option<usize> = None;

    for &line in lines {
        if let Some(backticks) = fence_backticks {
            if let Some(GoogleSectionItem::Field { body, .. }) = items.last_mut() {
                body.push(line);
            } else {
                items.push(GoogleSectionItem::Line(line));
            }
            if is_closing_code_fence(line, backticks) {
                fence_backticks = None;
            }
            continue;
        }

        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            if let Some(GoogleSectionItem::Field {
                trailing_blanks, ..
            }) = items.last_mut()
            {
                *trailing_blanks += 1;
            } else {
                items.push(GoogleSectionItem::Line(""));
            }
            continue;
        }

        let indent = leading_space_count(line);
        if indent <= body_indent {
            if kind != GoogleSectionKind::Prose
                && parse_google_section_header(trimmed).is_none()
                && let Some(entry) = parse_google_field_entry(trimmed, kind)
            {
                items.push(GoogleSectionItem::Field {
                    entry,
                    body: Vec::new(),
                    trailing_blanks: 0,
                });
                continue;
            }
            if let Some(GoogleSectionItem::Field {
                trailing_blanks, ..
            }) = items.last_mut()
            {
                let count = std::mem::take(trailing_blanks);
                items.extend(std::iter::repeat_n(GoogleSectionItem::Line(""), count));
            }
            if let Some(backticks) = code_fence_opening(line) {
                fence_backticks = Some(backticks);
            }
            items.push(GoogleSectionItem::Line(line));
        } else if let Some(GoogleSectionItem::Field {
            body,
            trailing_blanks,
            ..
        }) = items.last_mut()
        {
            body.extend(std::iter::repeat_n("", std::mem::take(trailing_blanks)));
            if let Some(backticks) = code_fence_opening(line) {
                fence_backticks = Some(backticks);
            }
            body.push(line);
        } else {
            items.push(GoogleSectionItem::Line(line));
        }
    }

    items
}

/// Return the exclusive end of the Google-style section whose header is at `header_index`. A
/// section ends at the first non-blank line indented no deeper than its header; blank lines
/// never end a section. `lines` must be dedented so that `leading_space_count` reflects
/// indentation relative to the docstring body.
fn google_section_end(lines: &[&str], header_index: usize, section_indent: usize) -> usize {
    let mut end = header_index + 1;
    while end < lines.len() {
        let line = lines[end];
        if !line.trim().is_empty() && leading_space_count(line) <= section_indent {
            break;
        }
        end += 1;
    }
    end
}

fn classify_google_section(header: &str) -> Option<GoogleSectionKind> {
    if is_google_section(header) {
        return Some(GoogleSectionKind::Fields);
    }
    match header {
        "Other Parameters" | "Attributes" | "Receives" | "Raises" | "Warns" => {
            Some(GoogleSectionKind::Fields)
        }
        "Returns" | "Return" | "Yields" | "Yield" => Some(GoogleSectionKind::Returns),
        "Example" | "Examples" | "Note" | "Notes" | "Warning" | "Warnings" | "Attention"
        | "Caution" | "Danger" | "Error" | "Hint" | "Important" | "Tip" | "References"
        | "See Also" | "Todo" => Some(GoogleSectionKind::Prose),
        _ => None,
    }
}

fn parse_google_section_header(trimmed: &str) -> Option<(&str, GoogleSectionKind)> {
    let header = trimmed.trim_end().strip_suffix(':')?;
    let kind = classify_google_section(header)?;
    Some((header, kind))
}

#[derive(Copy, Clone)]
enum DelimAction {
    Continue,
    Stop,
    Unbalanced,
}

fn scan_top_level(
    s: &str,
    mut on_char: impl FnMut(usize, char, usize) -> DelimAction,
) -> Option<usize> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        let depth = paren + bracket + brace;
        match on_char(idx, ch, depth) {
            DelimAction::Stop => return Some(idx),
            DelimAction::Unbalanced => return None,
            DelimAction::Continue => {}
        }
        match ch {
            '\'' | '"' if bracket > 0 || brace > 0 => quote = Some(ch),
            '(' => paren += 1,
            ')' => paren = paren.checked_sub(1)?,
            '[' => bracket += 1,
            ']' => bracket = bracket.checked_sub(1)?,
            '{' => brace += 1,
            '}' => brace = brace.checked_sub(1)?,
            _ => {}
        }
    }
    (paren == 0 && bracket == 0 && brace == 0).then_some(s.len())
}

fn find_top_level_colon(line: &str) -> Option<usize> {
    let mut found = None;
    scan_top_level(line, |idx, ch, depth| {
        if ch == ':' && depth == 0 {
            found = Some(idx);
            DelimAction::Stop
        } else {
            DelimAction::Continue
        }
    });
    found
}

fn is_valid_google_field_name(name: &str) -> bool {
    let rest = name
        .strip_prefix("**")
        .or_else(|| name.strip_prefix('*'))
        .unwrap_or(name);
    !rest.is_empty()
        && rest
            .split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

fn is_valid_google_return_type(head: &str) -> bool {
    if head.is_empty()
        || head.starts_with('[')
        || head.contains("](")
        || head.contains("://")
        || !head
            .chars()
            .all(|c| c.is_alphanumeric() || "_.[](|),*{}\"':-> ".contains(c))
    {
        return false;
    }
    // A quote outside brackets is prose, such as a dict key in a Returns
    // example, rather than part of a type.
    let mut has_top_level_quote = false;
    let _ = scan_top_level(head, |_, ch, depth| {
        if (ch == '\'' || ch == '"') && depth == 0 {
            has_top_level_quote = true;
        }
        DelimAction::Continue
    });
    if has_top_level_quote {
        return false;
    }
    let mut has_top_space = false;
    if scan_top_level(head, |_, ch, depth| {
        if ch.is_whitespace() && depth == 0 {
            has_top_space = true;
        }
        DelimAction::Continue
    })
    .is_none()
    {
        return false;
    }
    if !has_top_space {
        return head
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '(');
    }
    if let Some((lhs, rhs)) = head.split_once("->") {
        return is_valid_google_return_type(lhs.trim()) && is_valid_google_return_type(rhs.trim());
    }
    head.contains('|')
        && head
            .split('|')
            .all(|part| is_valid_google_return_type(part.trim()))
}

fn parse_google_field_entry(line: &str, kind: GoogleSectionKind) -> Option<GoogleFieldEntry<'_>> {
    let colon_idx = find_top_level_colon(line)?;
    let raw_desc = &line[colon_idx + 1..];
    if !raw_desc.is_empty() && !raw_desc.starts_with(char::is_whitespace) {
        return None;
    }
    let header = line[..colon_idx].trim();
    let desc = raw_desc.trim_start();
    if header.is_empty() {
        return None;
    }

    if kind == GoogleSectionKind::Fields
        && let Some(open_paren) = header.find('(')
        && header.ends_with(')')
    {
        let tail = &header[open_paren..];
        let balanced = scan_top_level(tail, |idx, ch, depth| {
            if ch == ')' && depth == 1 && idx + 1 != tail.len() {
                DelimAction::Unbalanced
            } else {
                DelimAction::Continue
            }
        })
        .is_some();
        let name = header[..open_paren].trim();
        let ty = tail[1..tail.len() - 1].trim();
        if balanced && is_valid_google_field_name(name) && !ty.is_empty() {
            return Some(GoogleFieldEntry {
                name,
                ty: Some(ty),
                desc,
            });
        }
    }

    let valid_head = match kind {
        GoogleSectionKind::Fields => is_valid_google_field_name(header),
        GoogleSectionKind::Returns => is_valid_google_return_type(header),
        GoogleSectionKind::Prose => false,
    };
    valid_head.then_some(GoogleFieldEntry {
        name: header,
        ty: None,
        desc,
    })
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum CodeBlockKind {
    /// A doctest example: lines starting with a `>>>` or `...` prompt, and the blank lines
    /// between them.
    ///
    /// Counts: `>>> add(1, 2)`, `... more`, and a bare `>>>`.
    /// Doesn't count: an output line such as `3`, which ends the block, or `>>>>` and `....`.
    Doctest,
    /// A reStructuredText literal block: the lines indented more than a preceding line that
    /// ends in `::`, and the blank lines between them.
    ///
    /// Counts: an indented `x = 1` after a line `Example::`.
    /// Doesn't count: a line no more indented than `Example::`, which ends the block; an
    /// indented line with no `::` line before it; a `::` line inside a fenced code block.
    Literal,
    /// A Markdown fenced code block written by the docstring author. It starts at a line of
    /// three or more backticks, optionally followed by an info string such as `python`, and ends
    /// at a line of at least as many backticks and nothing else.
    Fenced,
}

/// Return true if this line looks like a doctest prompt.
fn is_doctest_prompt(line: &str) -> bool {
    if line.starts_with(">>>") {
        return line.as_bytes().get(3).is_none_or(|b| *b != b'>');
    }
    if line.starts_with("...") {
        return line.as_bytes().get(3).is_none_or(|b| *b != b'.');
    }
    false
}

/// If this line opens a Markdown code fence, return its number of backticks: three or more,
/// optionally followed by an info string such as `python`. The info string cannot contain
/// backticks, so a line like ```` ```x = 1``` ```` is inline code rather than a fence.
fn code_fence_opening(line: &str) -> Option<usize> {
    let line = line.trim_start();
    let info = line.trim_start_matches('`');
    let backticks = line.len() - info.len();
    (backticks >= 3 && !info.contains('`')).then_some(backticks)
}

/// Return true if this line closes a fenced code block opened with `backticks` backticks. As in
/// CommonMark, the closing fence has at least as many backticks and nothing else.
fn is_closing_code_fence(line: &str, backticks: usize) -> bool {
    let line = line.trim();
    line.len() >= backticks && line.bytes().all(|b| b == b'`')
}

/// Strip a reStructuredText literal-block marker (`::`) and return the updated line.
fn strip_literal_block_marker(line: &str) -> Option<String> {
    let trimmed = line.trim_end();
    if trimmed == "::" {
        if line.trim() == "::" {
            return Some(String::new());
        }
        return Some(strip_one_trailing_colon(line));
    }
    if trimmed.ends_with("::") {
        return Some(strip_one_trailing_colon(line));
    }
    None
}

/// Remove a single trailing colon while preserving trailing whitespace.
fn strip_one_trailing_colon(line: &str) -> String {
    let trimmed = line.trim_end();
    let trimmed_len = trimmed.len();
    if trimmed_len == 0 {
        return line.to_owned();
    }
    if !trimmed.ends_with(':') {
        return line.to_owned();
    }
    let trailing = &line[trimmed_len..];
    let before_colon = &line[..trimmed_len - 1];
    format!("{before_colon}{trailing}")
}

/// Drop up to `indent` leading spaces for lines inside code fences.
fn strip_code_indent(line: &str, indent: usize) -> String {
    if line.trim().is_empty() {
        return String::new();
    }
    strip_leading_spaces(line, indent).to_owned()
}

/// Dedent a docstring line while keeping the first line intact.
fn dedent_docstring_line<'a>(line: &'a str, min_indent: usize, is_first: bool) -> &'a str {
    if is_first {
        return line;
    }
    strip_leading_spaces(line, min_indent)
}

/// Remove at most `max` leading spaces. A line may have fewer leading spaces than the indentation
/// being removed (e.g. a code block line that is less indented than the line that opened the
/// block), and since spaces are single-byte, the cut always lands on a char boundary.
fn strip_leading_spaces(line: &str, max: usize) -> &str {
    &line[leading_space_count(line).min(max)..]
}

fn strip_blockquote_prefix(line: &str, is_doctest_prompt: bool) -> &str {
    let mut content = line;
    if !is_doctest_prompt {
        while let Some(rest) = content.strip_prefix('>') {
            content = rest.strip_prefix(' ').unwrap_or(rest);
        }
    }
    content
}

/// Format a non-code line by handling blockquotes and preserving leading spaces.
fn format_non_code_line(line: &str, is_doctest_prompt: bool) -> String {
    let content = strip_blockquote_prefix(line, is_doctest_prompt);

    // Replace remaining leading spaces with &nbsp; or they might be ignored in markdown parsers.
    let leading_spaces = content.bytes().take_while(|&c| c == b' ').count();
    if leading_spaces > 0 {
        format!(
            "{}{}",
            "&nbsp;".repeat(leading_spaces),
            &content[leading_spaces..]
        )
    } else {
        content.to_owned()
    }
}

fn normalize_literal(docstring: &str) -> String {
    let normalized = docstring.replace("\r", "").replace("\t", "    ");
    let stripped = strip_literal_quotes(&normalized);
    stripped.replace("\r", "").replace("\t", "    ")
}

fn dedented_lines_for_parsing(docstring: &str) -> Vec<String> {
    let stripped = normalize_literal(docstring);
    let stripped = stripped.trim_end_matches('\n');
    if stripped.trim().is_empty() {
        return Vec::new();
    }

    let lines: Vec<&str> = stripped.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let min_indent = minimal_indentation(lines.iter().skip(1).copied());

    lines
        .into_iter()
        .enumerate()
        .filter(|(idx, line)| !(*idx == 0 && line.trim().is_empty()))
        .map(|(idx, line)| {
            if line.trim_end().is_empty() {
                String::new()
            } else if idx == 0 {
                line.trim_start().to_owned()
            } else {
                let start = min_indent.min(line.len());
                line[start..].to_owned()
            }
        })
        .collect()
}

/// Dedent a block of text while preserving blank lines, similar to how we handle docstrings.
pub fn dedent_block_preserving_layout(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }

    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }

    let min_indent = minimal_indentation(lines.iter().copied());
    let mut dedented = String::new();
    for line in lines {
        if line.trim().is_empty() {
            dedented.push('\n');
            continue;
        }
        let start = min_indent.min(line.len());
        dedented.push_str(&line[start..]);
        dedented.push('\n');
    }
    if !text.ends_with('\n') {
        dedented.push('\n');
    }
    Some(dedented)
}

fn leading_space_count(line: &str) -> usize {
    line.as_bytes().iter().take_while(|c| **c == b' ').count()
}

fn minimal_indentation<'a, I>(lines: I) -> usize
where
    I: Iterator<Item = &'a str>,
{
    lines
        .filter_map(|line| {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                None
            } else {
                Some(leading_space_count(line))
            }
        })
        .min()
        .unwrap_or(0)
}

/// Persist the documentation collected so far for the current parameters.
fn commit_parameter_doc(
    current_params: &mut Vec<String>,
    current_lines: &mut Vec<String>,
    docs: &mut HashMap<String, String>,
) {
    let content = current_lines.join("\n").trim().to_owned();
    current_lines.clear();
    if content.is_empty() {
        current_params.clear();
        return;
    }
    for name in current_params.drain(..) {
        docs.entry(name).or_insert_with(|| content.clone());
    }
}

/// Parse [`Sphinx`](https://www.sphinx-doc.org/en/master/usage/extensions/napoleon.html)
/// style `:param foo: description` blocks into a map of parameter docs.
fn parse_sphinx_params(lines: &[String], docs: &mut HashMap<String, String>) {
    let mut current_params = Vec::new();
    let mut current_lines = Vec::new();
    let mut base_indent = 0usize;

    for line in lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with(":param") {
            commit_parameter_doc(&mut current_params, &mut current_lines, docs);

            let rest = trimmed.trim_start_matches(":param").trim_start();
            let (name_part, desc_part) = match rest.split_once(':') {
                Some(parts) => parts,
                None => continue,
            };
            let name = name_part
                .split_whitespace()
                .last()
                .unwrap_or("")
                .trim_matches(',')
                .trim_end_matches(':')
                .trim_start_matches('*')
                .trim_start_matches('*')
                .to_owned();
            if name.is_empty() {
                continue;
            }
            base_indent = leading_space_count(line);
            current_params = vec![name];
            let desc = desc_part.trim_start();
            if !desc.is_empty() {
                current_lines.push(desc.to_owned());
            }
            continue;
        }

        if trimmed.starts_with(':') {
            commit_parameter_doc(&mut current_params, &mut current_lines, docs);
            continue;
        }

        if !current_params.is_empty() {
            if trimmed.is_empty() {
                commit_parameter_doc(&mut current_params, &mut current_lines, docs);
                continue;
            }
            let indent = leading_space_count(line);
            if indent > base_indent {
                current_lines.push(line.trim_start().to_owned());
            } else {
                commit_parameter_doc(&mut current_params, &mut current_lines, docs);
            }
        }
    }

    commit_parameter_doc(&mut current_params, &mut current_lines, docs);
}

fn is_google_section(header: &str) -> bool {
    matches!(
        header,
        "Args" | "Arguments" | "Parameters" | "Keyword Args" | "Keyword Arguments"
    )
}

/// Parse Google-style `Args:`/`Arguments:` sections of the form:
///
/// ```text
/// Args:
///     foo (int): description
///     bar: another description
/// ```
///
/// Sections inside fenced code blocks are ignored, matching the rendered docstring.
///
/// See <https://google.github.io/styleguide/pyguide.html#383-functions-and-methods>.
fn parse_google_params(lines: &[String], docs: &mut HashMap<String, String>) {
    let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut idx = 0usize;
    let mut fence_backticks: Option<usize> = None;
    while idx < lines.len() {
        if let Some(backticks) = fence_backticks {
            if is_closing_code_fence(&lines[idx], backticks) {
                fence_backticks = None;
            }
            idx += 1;
            continue;
        }
        if let Some(backticks) = code_fence_opening(&lines[idx]) {
            fence_backticks = Some(backticks);
            idx += 1;
            continue;
        }
        let trimmed = lines[idx].trim();
        let Some((header, GoogleSectionKind::Fields)) = parse_google_section_header(trimmed) else {
            idx += 1;
            continue;
        };
        if !is_google_section(header) {
            idx += 1;
            continue;
        }

        let section_indent = leading_space_count(&lines[idx]);
        let end = google_section_end(&line_refs, idx, section_indent);

        let section_lines: Vec<&str> = lines[idx + 1..end].iter().map(String::as_str).collect();
        for item in parse_google_section_items(&section_lines, GoogleSectionKind::Fields) {
            let GoogleSectionItem::Field { entry, body, .. } = item else {
                continue;
            };
            let mut combined = Vec::new();
            if !entry.desc.is_empty() {
                combined.push(entry.desc.to_owned());
            }
            if !body.is_empty() {
                let body_min_indent = minimal_indentation(body.iter().copied());
                let mut in_fence: Option<usize> = None;
                for line in body {
                    if line.trim().is_empty() {
                        combined.push(String::new());
                        continue;
                    }
                    let dedented = strip_leading_spaces(line, body_min_indent);
                    let trimmed = dedented.trim_start();
                    if let Some(backticks) = in_fence {
                        combined.push(dedented.to_owned());
                        if is_closing_code_fence(dedented, backticks) {
                            in_fence = None;
                        }
                    } else if let Some(backticks) = code_fence_opening(dedented) {
                        in_fence = Some(backticks);
                        combined.push(dedented.to_owned());
                    } else if trimmed.starts_with("- ")
                        || trimmed.starts_with("* ")
                        || trimmed.starts_with("+ ")
                    {
                        combined.push(dedented.to_owned());
                    } else {
                        combined.push(trimmed.to_owned());
                    }
                }
            }
            let mut params = vec![entry.name.trim_start_matches('*').to_owned()];
            commit_parameter_doc(&mut params, &mut combined, docs);
        }
        idx = end;
    }
}

/// Return true if `line` is the dashed underline of a numpydoc section header.
fn is_numpydoc_underline(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 3 && trimmed.bytes().all(|byte| byte == b'-')
}

fn is_numpydoc_section(header: &str) -> bool {
    matches!(header, "Parameters" | "Other Parameters")
}

/// Extract the names from a numpydoc parameter declaration such as
/// `x, y : int` or `*args`. The type is optional.
fn extract_numpydoc_param_names(line: &str) -> Option<Vec<String>> {
    let names = line.split_once(':').map_or(line, |(names, _)| names);
    let names = names
        .split(',')
        .map(|name| name.trim().trim_matches('`').trim_start_matches('*'))
        .filter(|name| {
            let mut chars = name.chars();
            chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    (!names.is_empty()).then_some(names)
}

/// Parse numpydoc-style `Parameters` sections of the form:
///
/// ```text
/// Parameters
/// ----------
/// foo : int
///     Description of foo.
/// bar, baz : str
///     Description of bar and baz.
/// ```
///
/// See <https://numpydoc.readthedocs.io/en/latest/format.html#parameters>.
fn parse_numpydoc_params(lines: &[String], docs: &mut HashMap<String, String>) {
    let mut in_section = false;
    let mut section_indent = 0usize;
    let mut current_params = Vec::new();
    let mut current_lines = Vec::new();
    let mut param_indent = 0usize;

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let indent = leading_space_count(line);

        // Within a parameter section, deeper-indented headings belong to descriptions.
        if !trimmed.is_empty()
            && (!in_section || indent <= section_indent)
            && lines.get(index + 1).is_some_and(|next| {
                leading_space_count(next) == indent && is_numpydoc_underline(next)
            })
        {
            commit_parameter_doc(&mut current_params, &mut current_lines, docs);
            in_section = is_numpydoc_section(trimmed);
            section_indent = indent;
            continue;
        }

        if indent == section_indent && is_numpydoc_underline(line) {
            continue;
        }

        if !in_section {
            continue;
        }

        if trimmed.is_empty() {
            if !current_params.is_empty()
                && current_lines
                    .last()
                    .is_some_and(|line: &String| !line.is_empty())
            {
                current_lines.push(String::new());
            }
            continue;
        }

        if let Some(names) = extract_numpydoc_param_names(trimmed)
            && (current_params.is_empty() || indent <= param_indent)
        {
            commit_parameter_doc(&mut current_params, &mut current_lines, docs);
            current_params = names;
            param_indent = indent;
            continue;
        }

        if !current_params.is_empty() {
            if indent > param_indent {
                current_lines.push(trimmed.to_owned());
            } else {
                commit_parameter_doc(&mut current_params, &mut current_lines, docs);
            }
        }
    }

    commit_parameter_doc(&mut current_params, &mut current_lines, docs);
}

/// Extract a map of `parameter -> markdown` documentation snippets from the
/// supplied docstring, supporting Sphinx (`:param foo:`), Google-style
/// (`Args:`), and numpydoc (`Parameters`) formats.
pub fn parse_parameter_documentation(docstring: &str) -> HashMap<String, String> {
    let lines = dedented_lines_for_parsing(docstring);
    let mut docs = HashMap::new();
    if lines.is_empty() {
        return docs;
    }
    parse_sphinx_params(&lines, &mut docs);
    parse_google_params(&lines, &mut docs);
    parse_numpydoc_params(&lines, &mut docs);
    docs
}

/// A parameter type written in a Sphinx field of a docstring.
#[derive(Debug, PartialEq, Eq)]
pub struct DocstringParamType<'a> {
    /// The type as written, for example `flask.Flask|flask.Blueprint`.
    pub type_text: &'a str,
    /// The byte offset of `type_text` within the docstring it was parsed from.
    pub offset: usize,
}

/// Extract the parameter types declared by Sphinx fields, keyed by parameter name. Both
/// `:param <type> <name>:` and `:type <name>: <type>` are recognized, and the latter wins
/// when a parameter has both.
///
/// `docstring` is used as written, so `offset` can be mapped back to the source file.
///
/// See <https://www.sphinx-doc.org/en/master/usage/domains/python.html#info-field-lists>.
pub fn parse_sphinx_param_types(docstring: &str) -> HashMap<&str, DocstringParamType<'_>> {
    let mut types = HashMap::new();
    for line in docstring.lines() {
        let Some((head, body)) = line
            .trim_start()
            .strip_prefix(':')
            .and_then(|x| x.split_once(':'))
        else {
            continue;
        };
        let (field, args) = head.split_once(char::is_whitespace).unwrap_or((head, ""));
        let args = args.trim();
        let (name, type_text) = match field {
            "param" | "parameter" | "arg" | "argument" => {
                match args.rsplit_once(char::is_whitespace) {
                    Some((type_text, name)) => (name, type_text.trim()),
                    None => continue,
                }
            }
            "type" => (args, body.trim()),
            _ => continue,
        };
        if type_text.is_empty() || (field != "type" && types.contains_key(name)) {
            continue;
        }
        // Both slices borrow from `docstring`, so their distance is the byte offset.
        let offset = type_text.as_ptr() as usize - docstring.as_ptr() as usize;
        types.insert(name, DocstringParamType { type_text, offset });
    }
    types
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use crate::docstring::CodeBlockKind;
    use crate::docstring::DocRanges;
    use crate::docstring::Docstring;
    use crate::docstring::DocstringRenderState;
    use crate::docstring::clean_annotated_doc;
    use crate::docstring::parse_parameter_documentation;
    use crate::docstring::parse_sphinx_param_types;

    #[test]
    fn test_clean_removes_double_multiline_double_quotes() {
        assert_eq!(
            Docstring::clean("\"\"\"test docstring\"\"\"").as_str(),
            "test docstring"
        );
    }
    #[test]
    fn test_clean_removes_multiline_single_quotes() {
        assert_eq!(
            Docstring::clean("\"\"\"test docstring\"\"\"").as_str(),
            "test docstring"
        );
    }

    #[test]
    fn test_clean_removes_single_quotes() {
        assert_eq!(
            Docstring::clean("\'test docstring\'").as_str(),
            "test docstring"
        );
    }

    #[test]
    fn test_clean_removes_raw_multiline_double_quotes() {
        assert_eq!(
            Docstring::clean("r\"\"\"test docstring\"\"\"").as_str(),
            "test docstring"
        );
    }

    #[test]
    fn test_clean_removes_raw_multiline_single_quotes() {
        assert_eq!(
            Docstring::clean("r\"\"\"test docstring\"\"\"").as_str(),
            "test docstring"
        );
    }

    #[test]
    fn test_clean_removes_double_quotes() {
        assert_eq!(
            Docstring::clean("\"test docstring\"").as_str(),
            "test docstring"
        );
    }

    #[test]
    fn test_clean_removes_carriage_returns() {
        assert_eq!(Docstring::clean("hello\rworld").as_str(), "helloworld");
    }

    #[test]
    fn test_clean_replaces_tabs_with_spaces() {
        assert_eq!(Docstring::clean("hello\tworld").as_str(), "hello    world");
    }

    #[test]
    fn test_clean_trims_shortest_whitespace_and_replaces_space_with_nbsp() {
        assert_eq!(
            Docstring::clean("\n  hello\n    world\n  test").as_str(),
            "  \nhello  \n&nbsp;&nbsp;world  \ntest"
        );
    }

    #[test]
    fn test_docstring_panic() {
        Docstring::clean(" F\n\u{85}");
    }

    #[test]
    fn test_docstring_code_block_line_less_indented_than_fence_starts_with_multibyte_char() {
        assert_eq!(
            Docstring::clean("\"\"\"Tree::\n\n      root\n    ├── a\"\"\"").as_str(),
            "Tree:  \n  \n```  \nroot  \n├── a  \n```"
        );
    }

    #[test]
    fn test_docstring_whitespace_only_line_with_multibyte_whitespace() {
        assert_eq!(
            Docstring::clean("\"\"\"x\n    a\n  \u{3000}\"\"\"").as_str(),
            "x  \na  \n\u{3000}"
        );
    }

    #[test]
    fn test_docstring_multiline_starts_at_first() {
        assert_eq!(
            Docstring::clean("\"\"\"hello\n  world\n  test\"\"\"").as_str(),
            "hello  \nworld  \ntest"
        );
    }

    #[test]
    fn test_docstring_preserves_doctest_prompt() {
        assert_eq!(
            Docstring::clean("\"\"\"Example\n>>> foo()\"\"\"").as_str(),
            "Example  \n```python  \n>>> foo()  \n```"
        );
    }

    #[test]
    fn test_docstring_literal_block_uses_code_fence() {
        assert_eq!(
            Docstring::clean(
                "\"\"\"Example::\n\n    >>> app = Flask(__name__)\n    >>> api = Api()\"\"\""
            )
            .as_str(),
            "Example:  \n  \n```python  \n>>> app = Flask(__name__)  \n>>> api = Api()  \n```"
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_indentation() {
        let docstring = r#""""
    **Example:**
    ```python
    test = Test(
        name = "Test"
    )
    ```
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"
**Example:**
```python
test = Test(
    name = "Test"
)
```
"#
        );
    }

    /// Return the line ranges that `DocstringRenderState` identifies as each kind of code block.
    fn code_block_ranges(lines: &[&str]) -> Vec<(CodeBlockKind, Range<usize>)> {
        let mut state = DocstringRenderState::new(false);
        let mut ranges: Vec<(CodeBlockKind, Range<usize>)> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            let before = state.code_block;
            state.handle_line(line, i == 0, 0);
            // A closing fence belongs to the block it closes.
            let fenced = before.filter(|kind| *kind == CodeBlockKind::Fenced);
            let Some(kind) = state.code_block.or(fenced) else {
                continue;
            };
            if before == Some(kind) {
                ranges.last_mut().expect("an open block has a range").1.end = i + 1;
            } else {
                ranges.push((kind, i..i + 1));
            }
        }
        ranges
    }

    #[test]
    fn test_docstring_code_block_ranges() {
        let lines = [
            "Summary",
            ">>> f()",
            "Example::",
            "",
            "    x = 1",
            "After",
            "```python",
            ">>> g()",
            "```",
            "```",
            "y = 2",
            "```",
            "Done",
        ];
        assert_eq!(
            code_block_ranges(&lines),
            vec![
                (CodeBlockKind::Doctest, 1..2),
                (CodeBlockKind::Literal, 4..5),
                (CodeBlockKind::Fenced, 6..9),
                (CodeBlockKind::Fenced, 9..12),
            ]
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_edge_cases() {
        // An unclosed fence runs to the end of the docstring.
        assert_eq!(
            code_block_ranges(&["```", "x = 1"]),
            vec![(CodeBlockKind::Fenced, 0..2)]
        );
        // An empty fence is still a code block.
        assert_eq!(
            code_block_ranges(&["```", "```", "after"]),
            vec![(CodeBlockKind::Fenced, 0..2)]
        );
        // Backticks that open and close on the same line are inline code, not a fence.
        assert_eq!(
            code_block_ranges(&["```x = 1```", "```", "y = 2", "```"]),
            vec![(CodeBlockKind::Fenced, 1..4)]
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_next_to_other_kinds() {
        // A `::` line inside a fence is code, so no literal block follows the fence.
        assert_eq!(
            code_block_ranges(&["```rst", "Example::", "```", "    indented"]),
            vec![(CodeBlockKind::Fenced, 0..3)]
        );
        // A fence right after a `::` marker wins, and the marker doesn't apply after it.
        assert_eq!(
            code_block_ranges(&["Example::", "", "```", "x", "```", "    after"]),
            vec![(CodeBlockKind::Fenced, 2..5)]
        );
        // Backticks inside a literal block are literal text.
        assert_eq!(
            code_block_ranges(&["Example::", "", "    ```", "    x", "Done"]),
            vec![(CodeBlockKind::Literal, 2..4)]
        );
        assert_eq!(
            code_block_ranges(&["Example::", "", "    x", "    ```", "    y", "Done"]),
            vec![(CodeBlockKind::Literal, 2..5)]
        );
        // An indented fence, as in a parameter description.
        assert_eq!(
            code_block_ranges(&[
                "Args:",
                "    x: an arg",
                "    ```",
                "    code",
                "    ```",
                "After"
            ]),
            vec![(CodeBlockKind::Fenced, 2..5)]
        );
        // A `>>>` line right after a fence starts a doctest block.
        assert_eq!(
            code_block_ranges(&["```", "x", "```", ">>> f()"]),
            vec![
                (CodeBlockKind::Fenced, 0..3),
                (CodeBlockKind::Doctest, 3..4)
            ]
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_closing_fence() {
        // The closing fence needs at least as many backticks as the opening one.
        assert_eq!(
            code_block_ranges(&["````", "```", "x", "````"]),
            vec![(CodeBlockKind::Fenced, 0..4)]
        );
        assert_eq!(
            code_block_ranges(&["```", "x", "````", "after"]),
            vec![(CodeBlockKind::Fenced, 0..3)]
        );
        // A line with an info string doesn't close a fence.
        assert_eq!(
            code_block_ranges(&["```", "```python", "x", "```"]),
            vec![(CodeBlockKind::Fenced, 0..4)]
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_rendering() {
        // A line ending in `::` inside a fence keeps both colons.
        assert_eq!(
            Docstring::clean("\"\"\"Summary\n```rst\nExample::\n```\n\"\"\"").as_str(),
            "Summary  \n```rst  \nExample::  \n```"
        );
        // An unclosed fence gets exactly one closing fence, as long as the opening one.
        assert_eq!(
            Docstring::clean("\"\"\"Summary\n```\nx = 1\n\"\"\"").as_str(),
            "Summary  \n```  \nx = 1  \n```"
        );
        assert_eq!(
            Docstring::clean("\"\"\"Summary\n````\nx = 1\n\"\"\"").as_str(),
            "Summary  \n````  \nx = 1  \n````"
        );
    }

    #[test]
    fn test_docstring_fenced_code_block_under_header() {
        let docstring = r#""""
    Examples:
        ```python
        test = Test(
            name = "Test"
        )
        ```
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"
**Examples:**
```python
test = Test(
    name = "Test"
)
```
"#
        );
    }

    #[test]
    fn test_parse_sphinx_param_docs() {
        let doc = r#"
:param foo: first line
    second line
:param str bar: another
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "first line\nsecond line");
        assert_eq!(docs.get("bar").unwrap(), "another");
    }

    #[test]
    fn test_parse_google_param_docs() {
        let doc = r#"
Args:
    foo (int): first line
        second line
    bar: final
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "first line\nsecond line");
        assert_eq!(docs.get("bar").unwrap(), "final");
    }

    #[test]
    fn test_parse_sphinx_empty_param() {
        let doc = r#"
:param foo:
:param bar: has description
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo"), None); // Empty params should not be included
        assert_eq!(docs.get("bar").unwrap(), "has description");
    }

    #[test]
    fn test_parse_sphinx_with_type_annotations() {
        let doc = r#"
:param int foo: an integer
:param str bar: a string
:param Optional[Dict[str, int]] baz: complex type
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "an integer");
        assert_eq!(docs.get("bar").unwrap(), "a string");
        assert_eq!(docs.get("baz").unwrap(), "complex type");
    }

    #[test]
    fn test_parse_sphinx_multiple_continuation_lines() {
        let doc = r#"
:param foo: line one
    line two
    line three
    line four
:param bar: single line
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("foo").unwrap(),
            "line one\nline two\nline three\nline four"
        );
        assert_eq!(docs.get("bar").unwrap(), "single line");
    }

    #[test]
    fn test_parse_sphinx_with_other_directives() {
        let doc = r#"
:param foo: the foo parameter
:param bar: the bar parameter
:return: the return value
:raises ValueError: when invalid
:type foo: int
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "the foo parameter");
        assert_eq!(docs.get("bar").unwrap(), "the bar parameter");
        // Other directives should not be included as parameters
        assert_eq!(docs.get("return"), None);
        assert_eq!(docs.get("raises"), None);
    }

    #[test]
    fn test_parse_sphinx_with_varargs() {
        let doc = r#"
:param *args: positional arguments
:param **kwargs: keyword arguments
:param regular: regular param
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("args").unwrap(), "positional arguments");
        assert_eq!(docs.get("kwargs").unwrap(), "keyword arguments");
        assert_eq!(docs.get("regular").unwrap(), "regular param");
    }

    #[test]
    fn test_parse_sphinx_indented_in_docstring() {
        let doc = r#"""
    Summary of function.

    :param foo: first param
        with continuation
    :param bar: second param
    """#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "first param\nwith continuation");
        assert_eq!(docs.get("bar").unwrap(), "second param");
    }

    #[test]
    fn test_parse_google_headers() {
        for header in [
            "Args",
            "Arguments",
            "Parameters",
            "Keyword Args",
            "Keyword Arguments",
        ] {
            let doc = format!("\n{header}:\n    foo: description\n");
            let docs = parse_parameter_documentation(&doc);
            assert_eq!(
                docs.get("foo").map(String::as_str),
                Some("description"),
                "header: {header}"
            );
        }
    }

    #[test]
    fn test_parse_google_deeply_indented_continuation() {
        let doc = r#"
Args:
    foo: first line
        second line
            third line deeply indented
        fourth line
    bar: simple
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("foo").unwrap(),
            "first line\nsecond line\nthird line deeply indented\nfourth line"
        );
        assert_eq!(docs.get("bar").unwrap(), "simple");
    }

    #[test]
    fn test_parse_google_no_type_annotation() {
        let doc = r#"
Args:
    foo: no type annotation
    bar (int): with type annotation
    baz: also no type
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "no type annotation");
        assert_eq!(docs.get("bar").unwrap(), "with type annotation");
        assert_eq!(docs.get("baz").unwrap(), "also no type");
    }

    #[test]
    fn test_parse_google_complex_type_annotations() {
        let doc = r#"
Args:
    foo (Optional[List[Dict[str, int]]]): complex type
    bar (Callable[[int, str], bool]): callable type
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "complex type");
        assert_eq!(docs.get("bar").unwrap(), "callable type");
    }

    #[test]
    fn test_parse_google_section_ends_with_other_section() {
        let doc = r#"
Args:
    foo: the foo param
    bar: the bar param

Returns:
    int: the return value

Raises:
    ValueError: when things go wrong
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "the foo param");
        assert_eq!(docs.get("bar").unwrap(), "the bar param");
        // Returns and Raises should not be parsed as params
        assert_eq!(docs.len(), 2);
    }

    #[test]
    fn test_parse_google_empty_parameter_description() {
        let doc = r#"
Args:
    foo:
    bar: has description
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo"), None); // Empty description should not be included
        assert_eq!(docs.get("bar").unwrap(), "has description");
    }

    #[test]
    fn test_parse_mixed_sphinx_and_google() {
        let doc = r#"
:param sphinx_param: using Sphinx style
    with continuation

Args:
    google_param: using Google style
    another_google: second Google param
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("sphinx_param").unwrap(),
            "using Sphinx style\nwith continuation"
        );
        assert_eq!(docs.get("google_param").unwrap(), "using Google style");
        assert_eq!(docs.get("another_google").unwrap(), "second Google param");
    }

    #[test]
    fn test_parse_sphinx_param_with_comma_in_type() {
        let doc = r#"
:param Dict[str, int] foo: dict param
:param Tuple[int, str, bool] bar: tuple param
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "dict param");
        assert_eq!(docs.get("bar").unwrap(), "tuple param");
    }

    #[test]
    fn test_parse_numpydoc_param_docs() {
        let doc = r#"
Parameters
----------
foo : int
    first line
    second line
bar : str
    another
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "first line\nsecond line");
        assert_eq!(docs.get("bar").unwrap(), "another");
    }

    #[test]
    fn test_parse_numpydoc_multiple_names_and_varargs() {
        let doc = r#"
Parameters
----------
foo, bar : int
    shared description
*args : tuple
    positional arguments
**kwargs : dict
    keyword arguments
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "shared description");
        assert_eq!(docs.get("bar").unwrap(), "shared description");
        assert_eq!(docs.get("args").unwrap(), "positional arguments");
        assert_eq!(docs.get("kwargs").unwrap(), "keyword arguments");
    }

    #[test]
    fn test_parse_numpydoc_other_parameters_and_section_end() {
        let doc = r#"
Parameters
----------
foo : int
    foo description

Other Parameters
----------------
bar : str
    bar description

Returns
-------
int
    the return value
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "foo description");
        assert_eq!(docs.get("bar").unwrap(), "bar description");
        assert_eq!(docs.len(), 2);
    }

    #[test]
    fn test_parse_numpydoc_indented_in_docstring() {
        let doc = r#"""
    Summary.

    Parameters
    ----------
    foo : int
        first line
        second line
    """#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "first line\nsecond line");
    }

    #[test]
    fn test_parse_numpydoc_type_with_default() {
        let doc = r#"
Parameters
----------
foo, bar : int, default: 1
    shared description
baz : Dict[str, int]
    complex type
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "shared description");
        assert_eq!(docs.get("bar").unwrap(), "shared description");
        assert_eq!(docs.get("baz").unwrap(), "complex type");
    }

    #[test]
    fn test_parse_numpydoc_without_description_is_ignored() {
        let doc = r#"
Parameters
----------
foo : int
bar : str
    bar description
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo"), None);
        assert_eq!(docs.get("bar").unwrap(), "bar description");
    }

    #[test]
    fn test_parse_numpydoc_untyped_params() {
        let doc = r#"
Parameters
----------
foo, bar
    shared description
*args
    positional arguments
**kwargs
    keyword arguments
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("foo").unwrap(), "shared description");
        assert_eq!(docs.get("bar").unwrap(), "shared description");
        assert_eq!(docs.get("args").unwrap(), "positional arguments");
        assert_eq!(docs.get("kwargs").unwrap(), "keyword arguments");
    }

    #[test]
    fn test_parse_numpydoc_preserves_multiple_paragraphs() {
        let doc = r#"
Parameters
----------
foo : int
    First paragraph.

    Second paragraph.
bar : str
    another
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("foo").unwrap(),
            "First paragraph.\n\nSecond paragraph."
        );
        assert_eq!(docs.get("bar").unwrap(), "another");
    }

    #[test]
    fn test_parse_numpydoc_literal_dashes() {
        let doc = r#"
Summary.

    Parameters
    ----------
    separator : str
        Example separator::

            ----

        Used between records.
    count : int
        Number of records.
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("separator").unwrap(),
            "Example separator::\n\n----\n\nUsed between records."
        );
        assert_eq!(docs.get("count").unwrap(), "Number of records.");
    }

    #[test]
    fn test_parse_numpydoc_nested_heading() {
        let doc = r#"
Parameters
----------
separator : str
    First paragraph.

    Details
    -------
    Used between records.
count : int
    Number of records.
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(
            docs.get("separator").unwrap(),
            "First paragraph.\n\nDetails\n-------\nUsed between records."
        );
        assert_eq!(docs.get("count").unwrap(), "Number of records.");
    }

    #[test]
    fn test_parse_numpydoc_misaligned_underline() {
        let doc = r#"
Parameters
    ----------
separator : str
    Used between records.
"#;
        let docs = parse_parameter_documentation(doc);
        assert!(docs.is_empty());
    }

    #[test]
    fn test_parse_numpydoc_indented_section_boundary() {
        let doc = r#"
Summary.

    Parameters
    ----------
    separator : str
        Used between records.

    Other Parameters
    ----------------
    count : int
        Number of records.

    Returns
    -------
    result : str
        Joined records.
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("separator").unwrap(), "Used between records.");
        assert_eq!(docs.get("count").unwrap(), "Number of records.");
        assert_eq!(docs.len(), 2);
    }

    #[test]
    fn test_parse_numpydoc_dedented_section_boundary() {
        let doc = r#"
Notes
-----
    Parameters
    ----------
    separator : str
        Used between records.

Returns
-------
result : str
    Joined records.
"#;
        let docs = parse_parameter_documentation(doc);
        assert_eq!(docs.get("separator").unwrap(), "Used between records.");
        assert_eq!(docs.len(), 1);
    }

    fn param_types(docstring: &str) -> Vec<(String, String)> {
        let types = parse_sphinx_param_types(docstring);
        for x in types.values() {
            assert_eq!(
                &docstring[x.offset..x.offset + x.type_text.len()],
                x.type_text
            );
        }
        let mut types = types
            .iter()
            .map(|(name, x)| (name.to_string(), x.type_text.to_owned()))
            .collect::<Vec<_>>();
        types.sort();
        types
    }

    fn expected(types: &[(&str, &str)]) -> Vec<(String, String)> {
        types
            .iter()
            .map(|(name, ty)| (name.to_string(), ty.to_string()))
            .collect()
    }

    #[test]
    fn test_parse_sphinx_param_types() {
        let doc = "Summary.\n\n    :param str name: the name\n    :param flask.Flask|flask.Blueprint app: app\n    :param untyped: no type\n    :type count: int\n    :returns: nothing\n";
        assert_eq!(
            param_types(doc),
            expected(&[
                ("app", "flask.Flask|flask.Blueprint"),
                ("count", "int"),
                ("name", "str"),
            ])
        );
    }

    #[test]
    fn test_parse_sphinx_param_types_type_field_wins() {
        let doc = ":type x: bytes\n:param str x: a\n";
        assert_eq!(param_types(doc), expected(&[("x", "bytes")]));
        let doc = ":param str x: a\n:type x: bytes\n";
        assert_eq!(param_types(doc), expected(&[("x", "bytes")]));
    }

    #[test]
    fn test_parse_sphinx_param_types_ignores_prose() {
        let doc = "Summary : with a colon.\n\nSee also: nothing (really): at all.\n:returns: x\n";
        assert_eq!(param_types(doc), expected(&[]));
    }

    #[test]
    fn test_clean_annotated_doc_dedents_multiline_text() {
        let literal = r#""""
        first line
            indented line
        """"#;
        assert_eq!(
            clean_annotated_doc(literal).as_deref(),
            Some("first line\n    indented line")
        );
        assert_eq!(clean_annotated_doc(r#"" ""#), None);
    }

    #[test]
    fn test_doc_ranges_size() {
        // `DocRanges` is stored for every export and class field.
        assert_eq!(size_of::<DocRanges>(), 16);
    }

    #[test]
    fn test_docstring_google_style_sections() {
        let docstring = r#""""Summary line.

    Args:
        x (int): The first parameter
            with a continuation line containing: colons.
        y (Literal["a:b"], optional): Parameter with colon in type.
        *args: Positional arguments.
        **kwargs: Keyword arguments.

    Returns:
        dict[str, int]: A mapping of results.

    Raises:
        ValueError: If x is negative.

    Examples:
        >>> add(1, 2)
        3

    Trailing paragraph outside section.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Summary line.

**Args:**
- **`x`** (`int`): The first parameter
  with a continuation line containing: colons.
- **`y`** (`Literal["a:b"], optional`): Parameter with colon in type.
- **`*args`**: Positional arguments.
- **`**kwargs`**: Keyword arguments.

**Returns:**
- **`dict[str, int]`**: A mapping of results.

**Raises:**
- **`ValueError`**: If x is negative.

**Examples:**
```python
>>> add(1, 2)
```
3

Trailing paragraph outside section.
"#
        );
    }

    #[test]
    fn test_docstring_google_prose_and_urls_not_misparsed() {
        let docstring = r#""""
    Returns:
        A dict with keys: a, b.
        See https://example.com for details.

    Note:
        First line
            Indented sub-line
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"
**Returns:**
A dict with keys: a, b.
See https://example.com for details.

**Note:**
First line
&nbsp;&nbsp;&nbsp;&nbsp;Indented sub-line
"#
        );
    }

    #[test]
    fn test_docstring_google_return_callable_type() {
        let docstring = r#""""
    Returns:
        (int, str) -> bool: True if the pair is accepted.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"
**Returns:**
- **`(int, str) -> bool`**: True if the pair is accepted.
"#
        );
    }

    #[test]
    fn test_docstring_google_shared_colon_parsing_with_parameter_docs() {
        let docstring = r#""""Process a value.

    Args:
        value (Literal["a:b"]): The value to use.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Process a value.

**Args:**
- **`value`** (`Literal["a:b"]`): The value to use.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("value").map(String::as_str),
            Some("The value to use.")
        );
    }

    #[test]
    fn test_docstring_google_returns_markdown_link_stays_prose() {
        let docstring = r#""""Look up a cached result.

    Returns:
        [Success](https://example.com): the cache can be reused.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Look up a cached result.

**Returns:**
[Success](https://example.com): the cache can be reused.
"#
        );
    }

    #[test]
    fn test_docstring_google_nested_section_inside_arg_keeps_next_arg() {
        let docstring = r#""""Open a connection.

    Args:
        timeout: Maximum wait.
            Note:
                Zero means no wait.
        retries: Number of retries.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Open a connection.

**Args:**
- **`timeout`**: Maximum wait.
  Note:
      Zero means no wait.
- **`retries`**: Number of retries.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("timeout").map(String::as_str),
            Some("Maximum wait.\nNote:\nZero means no wait.")
        );
        assert_eq!(
            docs.get("retries").map(String::as_str),
            Some("Number of retries.")
        );
    }

    #[test]
    fn test_docstring_google_preserves_nested_bullets_and_fenced_blocks() {
        let docstring = r#""""Configure items.

    Args:
        items: Items to process:
            - First point
                - Nested point
            ```python
            process(["a", "b"])
            ```
        flag: Boolean flag.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Configure items.

**Args:**
- **`items`**: Items to process:
  - First point
      - Nested point
  ```python
  process(["a", "b"])
  ```
- **`flag`**: Boolean flag.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("items").map(String::as_str),
            Some(
                "Items to process:\n- First point\n    - Nested point\n```python\nprocess([\"a\", \"b\"])\n```"
            )
        );
        assert_eq!(docs.get("flag").map(String::as_str), Some("Boolean flag."));
    }

    #[test]
    fn test_docstring_google_literal_blocks_and_fenced_colons_inside_args() {
        let docstring = r#""""Run task.

    Args:
        a: Example::

            x = 1
        b: Body example.
            Details::

                y = 2
        c: Fenced rst.
            ```rst
            Title::
            ```
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Run task.

**Args:**
- **`a`**: Example:

  ```
  x = 1
  ```
- **`b`**: Body example.
  Details:

  ```
  y = 2
  ```
- **`c`**: Fenced rst.
  ```rst
  Title::
  ```
"#
        );
    }

    #[test]
    fn test_docstring_google_line_zero_section_closes_at_next_section() {
        let docstring = r#""""Args:
        x (int): Input value.

    Returns:
        (int, str): Pair result.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"**Args:**
- **`x`** (`int`): Input value.

**Returns:**
- **`(int, str)`**: Pair result.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(docs.get("x").map(String::as_str), Some("Input value."));
        assert_eq!(docs.len(), 1);
    }

    #[test]
    fn test_docstring_google_fenced_block_at_body_indent_in_args() {
        let docstring = r#""""With options.

    Args:
        opts: Options dict, for example:
        ```
        key: value
        ```
        other: Another option.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"With options.

**Args:**
- **`opts`**: Options dict, for example:
```
key: value
```
- **`other`**: Another option.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("opts").map(String::as_str),
            Some("Options dict, for example:")
        );
        assert_eq!(docs.get("key"), None);
        assert_eq!(
            docs.get("other").map(String::as_str),
            Some("Another option.")
        );
    }

    #[test]
    fn test_docstring_google_fenced_block_at_body_indent_in_returns() {
        let docstring = r#""""Weird returns.

    Returns:
        Example:
        ```
        foo: not a type
        ```
        int: Real return.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Weird returns.

**Returns:**
Example:
```
foo: not a type
```
- **`int`**: Real return.
"#
        );
    }

    #[test]
    fn test_docstring_google_fenced_fake_args_are_not_parameter_docs() {
        let docstring = r#""""Consume a value.

    Example:
        ```
        Args:
            value: FAKE description from example.
        ```

    Args:
        value: Real description.
    """"#;
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("value").map(String::as_str),
            Some("Real description.")
        );
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Consume a value.

**Example:**
```
Args:
    value: FAKE description from example.
```

**Args:**
- **`value`**: Real description.
"#
        );
    }

    #[test]
    fn test_docstring_google_guide_example() {
        let docstring = r#""""Fetches rows from a Smalltable.

    Args:
      table_handle:
        An open smalltable.Table instance.
      keys:
        A sequence of strings representing the key of each table row to
        fetch.  String keys will be UTF-8 encoded.

    Returns:
      A dict mapping keys to the corresponding table row data
      fetched. Each row is represented as a tuple of strings. For example:

      {b'Serak': ('Rigel VII', 'Preparer'),
      b'Zim': ('Irk', 'Invader')}

      Returned keys are always bytes.

    Raises:
      IOError:
        An error occurred accessing the smalltable.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Fetches rows from a Smalltable.

**Args:**
- **`table_handle`**:
  An open smalltable.Table instance.
- **`keys`**:
  A sequence of strings representing the key of each table row to
  fetch.  String keys will be UTF-8 encoded.

**Returns:**
A dict mapping keys to the corresponding table row data
fetched. Each row is represented as a tuple of strings. For example:

{b'Serak': ('Rigel VII', 'Preparer'),
b'Zim': ('Irk', 'Invader')}

Returned keys are always bytes.

**Raises:**
- **`IOError`**:
  An error occurred accessing the smalltable.
"#
        );
        let docs = parse_parameter_documentation(docstring);
        assert_eq!(
            docs.get("table_handle").map(String::as_str),
            Some("An open smalltable.Table instance.")
        );
        assert_eq!(
            docs.get("keys").map(String::as_str),
            Some(
                "A sequence of strings representing the key of each table row to\nfetch.  String keys will be UTF-8 encoded."
            )
        );
    }

    #[test]
    fn test_docstring_google_class_attributes() {
        let docstring = r#""""Application configuration.

    Attributes:
      host: Server hostname.
      port: Listening port.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Application configuration.

**Attributes:**
- **`host`**: Server hostname.
- **`port`**: Listening port.
"#
        );
    }

    #[test]
    fn test_docstring_google_yields_section() {
        let docstring = r#""""Generate numbers.

    Yields:
        int: The next number.
    """"#;
        assert_eq!(
            Docstring::clean(docstring).replace("  \n", "\n"),
            r#"Generate numbers.

**Yields:**
- **`int`**: The next number.
"#
        );
    }
}
