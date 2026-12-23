//! Writing AsciiDoc.

use super::footnotes;
use super::is_block_macro;
use super::lines::is_directive;
use crate::inline::merge_adjacent_spans;
use crate::metadata::{Metadata, Value};
use crate::{
    AlertKind, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, SourceFormat, Span,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::borrow::Cow;
use std::io::Write;

/// Serializes a [`Document`] to AsciiDoc.
///
/// A first-level heading at the very beginning becomes the title of the document,
/// and the metadata becomes the attributes in its header. Each paragraph is
/// written as a single line. Text that would be mistaken for markup is escaped,
/// except for apostrophes, which AsciiDoc turns into typographic ones.
///
/// # Examples
///
/// ```
/// use tdoc::{asciidoc, doc};
///
/// let document = doc! {
///     h1 { "Title" }
///     p { "Hello " b { "World" } "!" }
///     ul { li { p { "One" } } li { p { "Two" } } }
/// };
///
/// let mut output = Vec::new();
/// asciidoc::write(&mut output, &document).unwrap();
/// assert_eq!(
///     String::from_utf8(output).unwrap(),
///     "= Title\n\nHello *World*!\n\n* One\n* Two\n"
/// );
/// ```
pub fn write<W: Write>(writer: &mut W, document: &Document) -> std::io::Result<()> {
    let mut output = String::new();
    let paragraphs = footnotes::insert(&document.paragraphs);
    let mut paragraphs = paragraphs.as_ref();

    if let Some((Paragraph::Header1 { content }, rest)) = paragraphs.split_first() {
        output.push_str(&format!("= {}\n", render_line(content)));
        paragraphs = rest;
    }
    if let Some(metadata) = &document.metadata {
        write_attributes(&mut output, metadata);
    }
    if !output.is_empty() && !paragraphs.is_empty() {
        output.push('\n');
    }
    write_blocks(&mut output, paragraphs, Context::default());
    writer.write_all(output.as_bytes())
}

pub(super) fn write_attributes(output: &mut String, metadata: &Metadata) {
    for (key, value) in metadata {
        let name: String = key
            .chars()
            // Some names have blanks in them, like `man manual`.
            .map(|ch| if is_word(ch) || ch == ' ' { ch } else { '-' })
            .collect();
        let name = name.trim_start_matches(['-', ' ']).trim_end();
        if name.is_empty() {
            continue;
        }
        let value = match value {
            Value::Bool(true) => String::new(),
            Value::Bool(false) | Value::Null => {
                output.push_str(&format!(":!{name}:\n"));
                continue;
            }
            Value::Array(values) => {
                let separator = if name == "authors" { "; " } else { ", " };
                let values: Vec<_> = values.iter().filter_map(scalar).collect();
                values.join(separator)
            }
            // There is no such thing as a structured attribute.
            Value::Object(_) => continue,
            value => scalar(value).unwrap_or_default(),
        };
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let value = value.replace('{', "\\{");
        output.push_str(format!(":{name}: {value}").trim_end());
        output.push('\n');
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Float(number) => Some(number.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// Where a block is. Nested lists and quotes are told apart by the length of
/// their markers.
#[derive(Clone, Copy, Default)]
pub(super) struct Context {
    pub bullets: usize,
    pub numbers: usize,
    pub definitions: usize,
    pub quotes: usize,
    /// Sections are not allowed inside of other blocks.
    pub is_nested: bool,
    /// Open blocks can't be inside of each other.
    pub is_in_open_block: bool,
}

pub(super) fn is_list(paragraph: &Paragraph) -> bool {
    matches!(
        paragraph,
        Paragraph::OrderedList { .. }
            | Paragraph::UnorderedList { .. }
            | Paragraph::Checklist { .. }
            | Paragraph::DefinitionList { .. }
    )
}

fn write_blocks(output: &mut String, paragraphs: &[Paragraph], context: Context) {
    let mut previous: Option<&Paragraph> = None;
    for paragraph in paragraphs {
        if let Some(previous) = previous {
            output.push('\n');
            // Without anything in between, the second list would be a part of
            // the first one.
            if is_list(previous) && is_list(paragraph) {
                output.push_str("//-\n\n");
            }
        }
        write_block(output, paragraph, context);
        previous = Some(paragraph);
    }
}

pub(super) fn write_block(output: &mut String, paragraph: &Paragraph, context: Context) {
    match paragraph {
        Paragraph::Text { content } => {
            output.push_str(&render_text(content));
            output.push('\n');
        }
        Paragraph::Header1 { content } => {
            // There's only one title, and that's written elsewhere.
            output.push_str(&format!("[discrete]\n= {}\n", render_line(content)));
        }
        Paragraph::Header2 { content } => write_heading(output, "==", content, context),
        Paragraph::Header3 { content } => write_heading(output, "===", content, context),
        Paragraph::Header4 { content } => write_heading(output, "====", content, context),
        Paragraph::Header5 { content } => write_heading(output, "=====", content, context),
        Paragraph::Header6 { content } => write_heading(output, "======", content, context),
        Paragraph::CodeBlock { content, .. } => write_code_block(output, content),
        Paragraph::UnorderedList { entries } => {
            let marker = "*".repeat(context.bullets + 1);
            let context = Context {
                bullets: context.bullets + 1,
                is_nested: true,
                ..context
            };
            for entry in entries {
                write_item(output, &marker, entry, context);
            }
        }
        Paragraph::OrderedList { entries } => {
            let marker = ".".repeat(context.numbers + 1);
            let context = Context {
                numbers: context.numbers + 1,
                is_nested: true,
                ..context
            };
            for entry in entries {
                write_item(output, &marker, entry, context);
            }
        }
        Paragraph::Checklist { items } => write_checklist(output, items, context.bullets + 1),
        Paragraph::DefinitionList { items } => write_definition_list(output, items, context),
        Paragraph::Quote { .. } | Paragraph::Alert { .. } => {
            // There are no other kinds of admonitions than these.
            let admonition = paragraph
                .alert()
                .filter(|alert| AlertKind::ALL.contains(alert));
            let children = match admonition {
                Some(alert) => {
                    output.push_str(&format!("[{}]\n", alert.name()));
                    Cow::Borrowed(paragraph.children())
                }
                None => paragraph.children_with_alert_title(None),
            };
            let delimiter = if admonition.is_some() { "=" } else { "_" };
            let delimiter = delimiter.repeat(4 + context.quotes);
            let context = Context {
                quotes: context.quotes + 1,
                is_nested: true,
                is_in_open_block: context.is_in_open_block,
                ..Context::default()
            };
            output.push_str(&format!("{delimiter}\n"));
            write_blocks(output, &children, context);
            output.push_str(&format!("{delimiter}\n"));
        }
        Paragraph::Table { rows } => write_table(output, rows),
        Paragraph::HorizontalRule => output.push_str("'''\n"),
        // They are where they are referred to. See `footnotes::insert`.
        Paragraph::Footnote { .. } => {}
    }
}

fn write_heading(output: &mut String, marker: &str, content: &[Span], context: Context) {
    if context.is_nested {
        output.push_str("[discrete]\n");
    }
    output.push_str(&format!("{marker} {}\n", render_line(content)));
}

fn write_code_block(output: &mut String, content: &[Span]) {
    let lines = code_lines(content);
    let delimiter = unique_delimiter("----", &lines);
    output.push_str(&format!("{delimiter}\n"));
    for line in lines {
        output.push_str(&line);
        output.push('\n');
    }
    output.push_str(&format!("{delimiter}\n"));
}

/// The lines of a code block.
pub(super) fn code_lines(content: &[Span]) -> Vec<String> {
    let mut text = String::new();
    for span in content {
        collect_text(span, &mut text);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    if text.is_empty() {
        return Vec::new();
    }
    // The preprocessor doesn't care about blocks.
    text.split('\n')
        .map(|line| match is_directive(line) {
            true => format!("\\{line}"),
            false => line.to_string(),
        })
        .collect()
}

/// Makes a delimiter longer until none of the lines looks like it.
pub(super) fn unique_delimiter(delimiter: &str, lines: &[String]) -> String {
    let mut delimiter = delimiter.to_string();
    while lines.iter().any(|line| line.trim_end() == delimiter) {
        let last = delimiter.chars().last().unwrap_or('-');
        delimiter.push(last);
    }
    delimiter
}

pub(super) fn write_item(output: &mut String, marker: &str, entry: &[Paragraph], context: Context) {
    let (text, attached) = match entry.split_first() {
        Some((Paragraph::Text { content }, rest)) => (render_attached_text(content), rest),
        _ => (EMPTY.to_string(), entry),
    };
    output.push_str(&format!("{marker} {text}\n"));
    write_attached_blocks(output, attached, context);
}

/// Writes everything in a list item that comes after its text.
fn write_attached_blocks(output: &mut String, blocks: &[Paragraph], context: Context) {
    // How many lists have to be left to get back to the current item.
    let mut depth = 0;
    let mut previous: Option<(&Paragraph, usize)> = None;
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 || !is_list(block) {
            if let Some((_, start)) = previous.filter(|(list, _)| needs_open_block(list, context)) {
                let text = output.split_off(start);
                let marker = if output.ends_with("+\n") { "" } else { "+\n" };
                output.push_str(&format!("{marker}--\n{text}--\n"));
                depth = 0;
            }
            output.push_str(&"\n".repeat(depth));
            output.push_str("+\n");
        }
        previous = Some((block, output.len()));
        write_block(output, block, context);
        depth = list_depth(block);
    }
}

/// Whether nothing can be attached to the item a list is in, unless the list is
/// enclosed in an open block. Blank lines only lead back from the innermost item if
/// there's nothing attached to that one. Otherwise, it's a single level at most, and
/// none at all after an image.
pub(super) fn needs_open_block(list: &Paragraph, context: Context) -> bool {
    fn last_entry(block: &Paragraph) -> Option<&[Paragraph]> {
        match block {
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                entries.last().map(Vec::as_slice)
            }
            Paragraph::DefinitionList { items } => {
                items.last().map(|item| item.definition.as_slice())
            }
            _ => None,
        }
    }
    let mut depth = 0;
    let mut block = list;
    let mut is_attached = false;
    while let Some(entry) = last_entry(block) {
        depth += 1;
        let Some(last) = entry.last() else {
            return false;
        };
        is_attached = entry.len() > 1 || !matches!(last, Paragraph::Text { .. });
        block = last;
    }
    let is_image = matches!(block, Paragraph::Text { content }
        if matches!(content.as_slice(), [span]
            if span.raw_source(SourceFormat::AsciiDoc).is_some_and(is_block_macro)));
    is_attached
        && !context.is_in_open_block
        && !matches!(block, Paragraph::Checklist { .. })
        && (depth > 1 || (depth == 1 && is_image))
}

/// Counts the lists that are still open after writing the given block.
pub(super) fn list_depth(block: &Paragraph) -> usize {
    fn checklist_depth(items: &[ChecklistItem]) -> usize {
        items
            .last()
            .map_or(0, |item| 1 + checklist_depth(&item.children))
    }
    let last_entry = match block {
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries.last(),
        Paragraph::DefinitionList { items } => items.last().map(|item| &item.definition),
        Paragraph::Checklist { items } => return checklist_depth(items),
        _ => None,
    };
    last_entry.map_or(0, |entry| 1 + entry.last().map_or(0, list_depth))
}

pub(super) fn write_checklist(output: &mut String, items: &[ChecklistItem], level: usize) {
    for item in items {
        let marker = "*".repeat(level);
        let state = if item.checked { 'x' } else { ' ' };
        let text = render_attached_text(&item.content);
        output.push_str(&format!("{marker} [{state}] {text}\n"));
        write_checklist(output, &item.children, level + 1);
    }
}

/// The markers for definition lists, by their depth.
pub(super) const DEFINITION_MARKERS: [&str; 4] = ["::", ":::", "::::", ";;"];

pub(super) fn write_definition_list(
    output: &mut String,
    items: &[DefinitionItem],
    context: Context,
) {
    let marker = DEFINITION_MARKERS[context.definitions.min(DEFINITION_MARKERS.len() - 1)];
    let context = Context {
        definitions: context.definitions + 1,
        is_nested: true,
        ..context
    };
    for item in items {
        for (idx, term) in item.terms.iter().enumerate() {
            if idx > 0 {
                output.push('\n');
            }
            output.push_str(&guard_line(&render_line(term)));
            output.push_str(marker);
        }
        if item.terms.is_empty() {
            output.push_str(EMPTY);
            output.push_str(marker);
        }
        match item.definition.split_first() {
            Some((Paragraph::Text { content }, rest)) => {
                output.push_str(&format!(" {}\n", render_attached_text(content)));
                write_attached_blocks(output, rest, context);
            }
            Some(_) => {
                output.push('\n');
                write_attached_blocks(output, &item.definition, context);
            }
            None => output.push_str(&format!(" {EMPTY}\n")),
        }
    }
}

fn write_table(output: &mut String, rows: &[crate::TableRow]) {
    let columns = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    if columns == 0 {
        return;
    }
    let has_header = !rows[0].cells.is_empty() && rows[0].cells.iter().all(|cell| cell.is_header);
    // A single line at the top would be taken for a header otherwise.
    let option = if has_header { "%header" } else { "%noheader" };
    output.push_str(&format!("[{option},cols=\"{columns}*\"]\n|===\n"));
    for (row_idx, row) in rows.iter().enumerate() {
        if row_idx > 0 {
            output.push('\n');
        }
        for column in 0..columns {
            let Some(cell) = row.cells.get(column) else {
                output.push_str("|\n");
                continue;
            };
            if cell.is_header && !(has_header && row_idx == 0) {
                output.push('h');
            }
            output.push_str(&format!("|{}\n", render_cell(&cell.content)));
        }
    }
    output.push_str("|===\n");
}

pub(super) fn render_cell(content: &[Span]) -> String {
    let mut content = content.to_vec();
    content.iter_mut().for_each(make_inline);
    let text = Renderer::render(&content, false);
    let lines: Vec<_> = text
        .split('\n')
        .map(|line| {
            if line.starts_with("//") {
                format!("{EMPTY}{line}")
            } else {
                line.replace('|', "\\|")
            }
        })
        .collect();
    let text = lines.join("\n");
    // Blanks at the start of a cell are ignored, but matter in code.
    if text.starts_with(' ') && !text.trim().is_empty() {
        return format!("{EMPTY}{text}");
    }
    text
}

/// Expands to nothing, but keeps what follows from being at the start of a line.
pub(super) const EMPTY: &str = "{empty}";

/// Renders the content of a paragraph, which can have multiple lines.
pub(super) fn render_text(spans: &[Span]) -> String {
    let text = Renderer::render(spans, false);
    if text.trim().is_empty() {
        return EMPTY.to_string();
    }
    let lines: Vec<_> = text.split('\n').map(guard_line).collect();
    lines.join("\n")
}

/// Like [`render_text`], but for text that has something in front of it, so it can't
/// be a block of its own.
pub(super) fn render_attached_text(spans: &[Span]) -> String {
    let mut spans = spans.to_vec();
    spans.iter_mut().for_each(make_inline);
    render_text(&spans)
}

/// Renders content that has to be on a single line.
pub(super) fn render_line(spans: &[Span]) -> String {
    let text = Renderer::render(spans, true);
    if text.trim().is_empty() {
        return EMPTY.to_string();
    }
    text
}

/// Makes sure that a line of text isn't taken for the start of another block.
pub(super) fn guard_line(line: &str) -> String {
    static BLOCK_START: Lazy<Regex> = Lazy::new(|| {
        Regex::new(concat!(
            r"^(?:\s",
            // Headings, lists and Markdown-style quotes.
            r"|(?:=+|#+|\*+|-+|\.+|•|>|\d+\.|[A-Za-z]\.|[ivxlcdmIVXLCDM]+\)|<(?:\d+|\.)>)(?:\s|$)",
            // Titles, attributes and checkboxes.
            r"|\.\.?[^\s.]|\[[ xX*]\]\s|:!?\w[^:]*:",
            // Comments, breaks and the delimiters of blocks.
            r"|//|'''|<<<|```|[|,:!]===|\+$|(?:_{4,}|\+{4,})$",
            r"|(?:NOTE|TIP|IMPORTANT|WARNING|CAUTION):\s)",
        ))
        .unwrap()
    });
    if line.starts_with('[') && line.ends_with(']') {
        // Marks after the brackets don't work with something in front of them.
        format!("{line}{EMPTY}")
    } else if BLOCK_START.is_match(line) {
        format!("{EMPTY}{line}")
    } else {
        line.to_string()
    }
}

/// Whether there's anything in a span, including links that only have a target.
fn is_visible(span: &Span) -> bool {
    !span.text.is_empty()
        || span.style == InlineStyle::Footnote
        || (span.style == InlineStyle::Link
            && span.link_target.as_ref().is_some_and(|t| !t.is_empty()))
        || span.children.iter().any(is_visible)
}

/// Whether there's something in the text like `name:target[...]`.
fn contains_macro(text: &str) -> bool {
    static MACRO: Lazy<Regex> = Lazy::new(|| Regex::new(r"\w:\S*\[").unwrap());
    MACRO.is_match(text)
}

/// Whether there's something in the text that ends the term of a definition list.
fn ends_term(text: &str) -> bool {
    [":: ", ";; "].iter().any(|marker| text.contains(marker))
}

/// The characters that enclose formatted text.
const MARKS: [char; 7] = ['*', '_', '`', '#', '^', '~', '+'];

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_space(ch: Option<char>) -> bool {
    ch.is_none_or(char::is_whitespace)
}

fn collect_text(span: &Span, text: &mut String) {
    text.push_str(&span.text);
    for child in &span.children {
        collect_text(child, text);
    }
}

fn mark_of(style: InlineStyle) -> Option<char> {
    match style {
        InlineStyle::Bold => Some('*'),
        InlineStyle::Italic => Some('_'),
        InlineStyle::Code => Some('`'),
        InlineStyle::Highlight | InlineStyle::Underline | InlineStyle::Strike => Some('#'),
        InlineStyle::None | InlineStyle::Link | InlineStyle::Footnote => None,
    }
}

/// Counts how often each of the [`MARKS`] occurs. One that appears only once has
/// no counterpart, so there's no need to escape it.
fn count_marks(span: &Span, counts: &mut [usize; MARKS.len()]) {
    let mut add = |text: &str| {
        for ch in text.chars() {
            if let Some(idx) = MARKS.iter().position(|mark| *mark == ch) {
                counts[idx] += 1;
            }
        }
    };
    add(&span.text);
    if let Some(source) = span.raw_source(SourceFormat::AsciiDoc) {
        add(source);
    }
    if let Some(target) = &span.link_target {
        // The target might need a passthrough.
        add("++");
        add(target);
    }
    match span.style {
        InlineStyle::Code => add("``++"),
        style => {
            if let Some(mark) = mark_of(style) {
                add(&format!("{mark}{mark}"));
            }
        }
    }
    for child in &span.children {
        count_marks(child, counts);
    }
}

/// The source of a block doesn't work next to other text.
fn make_inline(span: &mut Span) {
    let Some(raw) = &mut span.raw else {
        return;
    };
    if raw.format != SourceFormat::AsciiDoc || !is_block_macro(&raw.text) {
        return;
    }
    match raw.text.strip_prefix("image::") {
        Some(rest) => raw.text = format!("image:{rest}"),
        None => span.raw = None,
    }
}

struct Renderer {
    output: String,
    /// How often each of the marks is used in the whole paragraph.
    counts: [usize; MARKS.len()],
    /// The styles around the current position.
    active: Vec<InlineStyle>,
    /// How the innermost `#` around the current position has been written.
    hash: Hash,
    in_link: bool,
    /// Links are replaced before footnotes, so only brackets in plain text are a problem.
    in_footnote: bool,
    single_line: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Hash {
    None,
    Single,
    Double,
}

impl Renderer {
    fn render(spans: &[Span], single_line: bool) -> String {
        let mut spans = merge_adjacent_spans(spans);
        if spans.len() > 1 || single_line {
            spans.iter_mut().for_each(make_inline);
        }
        let mut counts = [0; MARKS.len()];
        for span in &spans {
            count_marks(span, &mut counts);
        }
        let mut renderer = Renderer {
            output: String::new(),
            counts,
            active: Vec::new(),
            hash: Hash::None,
            in_link: false,
            in_footnote: false,
            single_line,
        };
        renderer.spans(&spans, None);
        renderer.output
    }

    fn count(&self, mark: char) -> usize {
        MARKS
            .iter()
            .position(|other| *other == mark)
            .map_or(0, |idx| self.counts[idx])
    }

    fn spans(&mut self, spans: &[Span], next: Option<char>) {
        for (idx, span) in spans.iter().enumerate() {
            let next = spans[idx + 1..]
                .iter()
                .find_map(|span| self.first_char(span))
                .or(next);
            self.span(span, next);
        }
    }

    /// The first character that will be written for a span.
    fn first_char(&self, span: &Span) -> Option<char> {
        if let Some(source) = span.raw_source(SourceFormat::AsciiDoc) {
            return source.chars().next();
        }
        let mut text = String::new();
        collect_text(span, &mut text);
        match span.style {
            InlineStyle::Link if !self.in_link && span.link_target.is_some() => Some('l'),
            InlineStyle::Footnote => Some('f'),
            _ if !is_visible(span) => None,
            InlineStyle::Underline | InlineStyle::Strike => Some('['),
            style => match mark_of(style) {
                Some(mark) => Some(mark),
                None if !span.text.is_empty() => span.text.chars().next(),
                None => span
                    .children
                    .iter()
                    .find_map(|child| self.first_char(child)),
            },
        }
    }

    fn span(&mut self, span: &Span, next: Option<char>) {
        if let Some(source) = span.raw_source(SourceFormat::AsciiDoc) {
            self.output.push_str(source);
            self.separate_brackets(next);
            return;
        }
        match span.style {
            InlineStyle::Link => self.link(span, next),
            InlineStyle::Footnote => self.footnote(span, next),
            InlineStyle::Code if self.active.contains(&InlineStyle::Code) => {
                self.content(span, next)
            }
            InlineStyle::Code => self.code(span, next),
            style => match mark_of(style) {
                Some(mark) if !self.active.contains(&style) => self.styled(span, style, mark, next),
                _ => self.content(span, next),
            },
        }
    }

    fn content(&mut self, span: &Span, next: Option<char>) {
        if !span.text.is_empty() {
            let next = span
                .children
                .iter()
                .find_map(|child| self.first_char(child))
                .or(next);
            self.text(&span.text, next);
        }
        self.spans(&span.children, next);
    }

    /// Whether a single mark on each side is enough. That's only the case if there
    /// is no letter next to them on the outside, and no space on the inside. Angle
    /// brackets have become entities by the time the marks are looked at, and end
    /// with a semicolon.
    fn can_be_constrained(&self, text: &str, mark: char, next: Option<char>) -> bool {
        let is_quote = |ch: char| mark == '`' && matches!(ch, '"' | '\'' | '`');
        let starts = self.output.chars().next_back().is_none_or(|ch| {
            !is_word(ch) && !matches!(ch, '&' | ';' | ':' | '}' | '<' | '>') && !is_quote(ch)
        });
        let ends = next.is_none_or(|ch| !is_word(ch) && !is_quote(ch));
        // Two of the same kind in a row would look like a double mark.
        let is_adjacent = self.output.ends_with(mark) || next == Some(mark);
        starts
            && ends
            && !is_adjacent
            && !text.starts_with(char::is_whitespace)
            && !text.ends_with(char::is_whitespace)
    }

    fn styled(&mut self, span: &Span, style: InlineStyle, mark: char, next: Option<char>) {
        let mut text = String::new();
        collect_text(span, &mut text);
        if !is_visible(span) {
            // There might still be the source of something invisible.
            self.content(span, next);
            return;
        }

        let mut is_single = self.can_be_constrained(&text, mark, next);
        let outer_hash = self.hash;
        if mark == '#' {
            match outer_hash {
                Hash::None => {}
                // Double marks are handled before single ones.
                Hash::Single => is_single = false,
                Hash::Double => {
                    self.content(span, next);
                    return;
                }
            }
            self.hash = if is_single {
                Hash::Single
            } else {
                Hash::Double
            };
        }
        let marks = mark.to_string().repeat(if is_single { 1 } else { 2 });
        match style {
            InlineStyle::Underline => self.output.push_str("[.underline]"),
            InlineStyle::Strike => self.output.push_str("[.line-through]"),
            _ => {}
        }
        self.output.push_str(&marks);
        self.active.push(style);
        self.content(span, Some(mark));
        self.active.pop();
        self.output.push_str(&marks);
        self.hash = outer_hash;
    }

    fn code(&mut self, span: &Span, next: Option<char>) {
        let mut text = String::new();
        collect_text(span, &mut text);
        if !is_visible(span) {
            self.content(span, next);
            return;
        }
        let is_single = self.can_be_constrained(&text, '`', next);
        let marks = if is_single { "`" } else { "``" };

        let is_plain = |text: &str| {
            text.chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '.' | ',' | '/' | '-'))
                && !["--", "...", "  "].iter().any(|seq| text.contains(seq))
        };
        let has_styles = span
            .children
            .iter()
            .any(|child| child.style != InlineStyle::None || !child.children.is_empty());
        let has_space_around = text.starts_with(' ') || text.ends_with(' ');
        self.output.push_str(marks);
        if has_styles || text.contains('\n') {
            self.active.push(InlineStyle::Code);
            self.content(span, Some('`'));
            self.active.pop();
        } else if is_plain(&text) {
            self.output.push_str(&text);
        } else if has_space_around
            || self.in_link
            || text.contains(['+', '`', '\\'])
            || contains_macro(&text)
            || ends_term(&text)
        {
            for ch in text.chars() {
                if ch.is_alphanumeric() || ch == ' ' {
                    self.output.push(ch);
                } else {
                    self.push_entity(ch);
                }
            }
        } else {
            self.output.push_str(&format!("+{text}+"));
        }
        self.output.push_str(marks);
    }

    fn link(&mut self, span: &Span, next: Option<char>) {
        // A target that is all of these characters doesn't look like markup.
        static SAFE_TARGET: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"^[\w/%@?&=;!$:.,-]+(?:#[\w/.-]*)?$").unwrap());
        static UNSAFE_TARGET: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"__|--|\.\.\.|\b_|_\b|&#?\w+;").unwrap());

        let target = span.link_target.as_deref().unwrap_or("");
        if target.is_empty() || self.in_link {
            self.content(span, next);
            return;
        }

        let is_safe = SAFE_TARGET.is_match(target)
            && !UNSAFE_TARGET.is_match(target)
            && (!target.contains('#') || self.count('#') == 1);
        let previous = self.output.chars().next_back();
        let is_url = ["http://", "https://", "ftp://", "irc://"]
            .iter()
            .any(|scheme| target.starts_with(scheme));
        let has_content = !span.text.is_empty()
            || span
                .children
                .iter()
                .any(|child| is_visible(child) || child.raw.is_some());

        if is_url && is_safe && (is_space(previous) || previous == Some('(')) {
            self.output.push_str(target);
            let ends_with_word = target.ends_with(|ch: char| ch.is_alphanumeric() || ch == '/');
            if !has_content && is_space(next) && ends_with_word {
                return;
            }
        } else if let Some(address) = target.strip_prefix("mailto:").filter(|_| is_safe) {
            self.output.push_str("mailto:");
            self.output.push_str(address);
        } else if let Some(id) = target.strip_prefix('#').filter(|id| {
            // Anything with an uppercase letter could be the title of a section.
            let is_id = |ch: char| (is_word(ch) && !ch.is_uppercase()) || ch == '-';
            !id.is_empty() && id.chars().all(is_id) && !id.contains("--")
        }) {
            self.output.push_str(&format!("xref:{id}"));
        } else {
            let path = target.split('#').next().unwrap_or(target);
            let is_document = !target.contains("://")
                && [".adoc", ".asciidoc", ".asc"]
                    .iter()
                    .any(|extension| path.ends_with(extension));
            // Without a text, this would show the name of the HTML file.
            let macro_name = if is_document && is_safe && has_content {
                "xref"
            } else {
                "link"
            };
            if is_safe {
                self.output.push_str(&format!("{macro_name}:{target}"));
            } else {
                let target = target.replace("++", "%2B%2B").replace(' ', "%20");
                self.output.push_str(&format!("{macro_name}:++{target}++"));
            }
        }

        self.output.push('[');
        let start = self.output.len();
        self.in_link = true;
        self.content(span, Some(']'));
        self.in_link = false;
        // What's left of these are the attributes of styles and the source of
        // images.
        let content = self.output.split_off(start);
        self.output.push_str(&content.replace(']', "\\]"));
        self.output.push(']');
        self.separate_brackets(next);
    }

    /// Writes a footnote that [`footnotes::insert`] has put here.
    fn footnote(&mut self, span: &Span, next: Option<char>) {
        let id = span.link_target.as_deref().unwrap_or_default();
        self.output.push_str(&format!("footnote:{id}["));
        let start = self.output.len();
        self.in_footnote = true;
        self.spans(&span.children, Some(']'));
        self.in_footnote = false;
        if !span.children.is_empty() && self.output.len() == start {
            // Attributes such as `{empty}` are gone when the brackets are looked at.
            self.output.push_str("&#8203;");
        }
        self.output.push(']');
        self.separate_brackets(next);
    }

    /// Something in brackets right before a mark would be its attributes.
    fn separate_brackets(&mut self, next: Option<char>) {
        if self.output.ends_with(']') && next.is_some_and(|ch| MARKS.contains(&ch)) {
            self.output.push_str(EMPTY);
        }
    }

    fn push_entity(&mut self, ch: char) {
        self.output.push_str(&format!("&#{};", ch as u32));
    }

    fn text(&mut self, text: &str, next: Option<char>) {
        let chars: Vec<char> = text.chars().filter(|ch| *ch != '\r').collect();
        for (idx, &ch) in chars.iter().enumerate() {
            if ch == '\n' {
                self.line_break(&chars, idx, next);
            } else if (ch == ']' && self.in_footnote && !self.in_link)
                || self.needs_escape(&chars, idx, next)
            {
                self.push_entity(ch);
            } else {
                self.output.push(ch);
            }
        }
    }

    fn line_break(&mut self, chars: &[char], idx: usize, next: Option<char>) {
        if self.single_line {
            self.output.push(' ');
            return;
        }
        if self.output.is_empty() || self.output.ends_with('\n') {
            self.output.push_str(EMPTY);
        }
        self.output.push_str(" +\n");
        if idx + 1 == chars.len() && next.is_none() {
            self.output.push_str(EMPTY);
        }
    }

    fn needs_escape(&self, chars: &[char], idx: usize, next: Option<char>) -> bool {
        let ch = chars[idx];
        let is_last = idx + 1 == chars.len();
        let previous = match idx {
            0 => self.output.chars().next_back(),
            _ => Some(chars[idx - 1]),
        };
        let following = |offset: usize| {
            let idx = idx + offset;
            match idx.cmp(&chars.len()) {
                std::cmp::Ordering::Less => Some(chars[idx]),
                std::cmp::Ordering::Equal => next,
                std::cmp::Ordering::Greater => None,
            }
        };
        let (second, third) = (following(1), following(2));
        let is_word_at = |ch: Option<char>| ch.is_some_and(is_word);
        let ends_list_marker = |marker: char| {
            // Whether this is part of a run of characters that ends a term.
            let is_run = previous == Some(marker) || second == Some(marker);
            let end = chars[idx..].iter().find(|ch| **ch != marker).copied();
            is_run && is_space(end)
        };

        if self.in_link && matches!(ch, '[' | ']' | '=' | '"' | '^') {
            return true;
        }
        match ch {
            // Not visible in the source otherwise, and lost at the end of a line.
            '\u{a0}' => true,
            '+' if is_space(previous) && (second.is_none() || second == Some('\n')) => true,
            '*' | '_' | '`' | '#' | '^' | '~' | '+' => {
                let is_alone = is_space(previous) && is_space(second);
                let is_inside_word = !matches!(ch, '^' | '~')
                    && previous.is_some_and(char::is_alphanumeric)
                    && !is_last
                    && second.is_some_and(char::is_alphanumeric);
                self.count(ch) > 1 && !is_alone && !is_inside_word
            }
            '-' => {
                previous == Some('<')
                    || second == Some('>')
                    || (second == Some('-')
                        && ((is_space(previous) && is_space(third)) || is_word_at(previous)))
            }
            // Together with a backtick, these are typographic quotes.
            '"' | '\'' => is_last && next == Some('`'),
            '$' => second == Some('$'),
            '=' => previous == Some('<') || second == Some('>'),
            '<' => previous == Some('<'),
            '.' => second == Some('.') && third == Some('.'),
            '(' => {
                let rest: String = chars[idx + 1..].iter().take(3).collect();
                previous == Some('(') || ["C)", "R)", "TM)"].iter().any(|s| rest.starts_with(s))
            }
            '[' => previous == Some('['),
            // This would be the attributes of the style.
            ']' => is_last && next.is_some_and(|ch| MARKS.contains(&ch)),
            '{' => is_word_at(second),
            '&' => {
                let rest: String = chars[idx + 1..]
                    .iter()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || **ch == '#' || **ch == ';')
                    .collect();
                rest.contains(';')
            }
            '\\' => {
                (is_last && next.is_some())
                    || second.is_some_and(|ch| !ch.is_alphanumeric() && !ch.is_whitespace())
            }
            ':' => {
                let word: String = chars[..idx]
                    .iter()
                    .rev()
                    .take_while(|ch| ch.is_ascii_alphabetic())
                    .collect();
                let is_url = second == Some('/')
                    && third == Some('/')
                    && ["ptth", "sptth", "ptf", "cri", "elif"]
                        .iter()
                        .any(|scheme| word.to_ascii_lowercase().starts_with(scheme));
                let is_macro = (is_word_at(previous) || previous == Some(':'))
                    && chars[idx..]
                        .iter()
                        .take_while(|ch| !ch.is_whitespace())
                        .any(|ch| *ch == '[');
                is_url || is_macro || ends_list_marker(':')
            }
            // This could also be next to the end of an entity.
            ';' => ends_list_marker(';') || (is_space(second) && self.output.ends_with(';')),
            '@' => is_word_at(previous) && second.is_some_and(char::is_alphanumeric),
            _ => false,
        }
    }
}
