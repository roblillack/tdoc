//! Writing only those parts of an AsciiDoc file that were edited.
//!
//! What tells the parts of an AsciiDoc file apart are markers and delimiters, not
//! indentation. Where a block ends up decides what those have to look like, which is
//! what the [`Context`] is for.

use super::lines::{condition_depth, is_comment, is_directive, line_around};
use super::writer::{
    code_lines, guard_line, is_list, list_depth, needs_open_block, render_attached_text,
    render_cell, render_line, render_text, unique_delimiter, write, write_attributes, write_block,
    write_checklist, write_definition_list, write_item, Context, DEFINITION_MARKERS, EMPTY,
};
use crate::metadata::Metadata;
use crate::source::{
    checklist_similarity, entry_similarity, group, is_empty, join_items, line_break, plain_text,
    plan, similarity, splice_blocks, text_similarity, with_line_breaks, Container, ContainerKind,
    Inner, Op, SourceBlock, SourceCell, SourceDefinition, SourceDocument, SourceItem, SourceRow,
    Syntax,
};
use crate::{
    ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, Span, TableCell, TableRow,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::io::{self, Write};
use std::ops::Range;

/// Writes `document`, an edited copy of `original.document()`, by copying the
/// source text of everything that is unchanged. Only new and edited paragraphs are
/// written anew, and even those keep what is around their text, such as the
/// attributes of a block, its delimiters, and the marker of a heading. In lists,
/// quotes and tables, this goes for each of the parts inside.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::{asciidoc, Span};
///
/// let source = "= Title\n:toc:\n\n// A comment\n[.lead]\nHello\n\n- One\n- Two\n";
/// let original = asciidoc::parse_with_source(Cursor::new(source)).unwrap();
///
/// let mut document = original.document().clone();
/// document.paragraphs[1].content_mut().push(Span::new_text(" World"));
///
/// let mut output = Vec::new();
/// asciidoc::write_spliced(&mut output, &original, &document).unwrap();
/// assert_eq!(
///     String::from_utf8(output).unwrap(),
///     "= Title\n:toc:\n\n// A comment\n[.lead]\nHello World\n\n- One\n- Two\n"
/// );
/// ```
pub fn write_spliced<W: Write>(
    writer: &mut W,
    original: &SourceDocument,
    document: &Document,
) -> io::Result<()> {
    let source = original.source();
    let old = original.document();
    if old.paragraphs.is_empty() && source.trim().is_empty() {
        return write(writer, document);
    }

    let header = original.preamble();
    let title = original
        .blocks()
        .first()
        .filter(|block| block.range.start < header.len());
    let (old_title, old_content) = old.paragraphs.split_at(usize::from(title.is_some()));
    let blocks = rebase(&original.blocks()[old_title.len()..], old_title.len());

    // A heading at the start is the title, unless there is one in the content.
    let starts_with =
        |paragraphs: &[Paragraph]| matches!(paragraphs.first(), Some(Paragraph::Header1 { .. }));
    let has_title =
        starts_with(&document.paragraphs) && (title.is_some() || !starts_with(&old.paragraphs));
    let (new_title, new_content) = document.paragraphs.split_at(usize::from(has_title));

    let new_header = if old_title == new_title && old.metadata == document.metadata {
        header.to_string()
    } else {
        splice_header(
            header,
            title,
            new_title.first(),
            old.metadata.as_ref().unwrap_or(&Metadata::new()),
            document.metadata.as_ref().unwrap_or(&Metadata::new()),
            line_break(source),
        )
    };
    let container = Container {
        source,
        range: header.len()..source.len(),
        blocks: &blocks,
        paragraphs: old_content,
        prefix: String::new(),
        kind: ContainerKind::Document,
    };
    let content = splice_blocks(&container, new_content, &AsciidocSyntax::default())?;

    writer.write_all(new_header.as_bytes())?;
    let mut content = content.as_str();
    if new_header.is_empty() && !header.is_empty() {
        content = content.trim_start_matches(['\r', '\n']);
    }
    if !new_header.is_empty() && !content.trim().is_empty() {
        if !new_header.ends_with('\n') {
            writer.write_all(line_break(source).as_bytes())?;
        }
        if header.is_empty() && !content.starts_with(['\r', '\n']) {
            writer.write_all(line_break(source).as_bytes())?;
        }
    }
    writer.write_all(content.as_bytes())
}

/// Metadata that can come from the lines below the title.
const AUTHOR_KEYS: [&str; 6] = [
    "author",
    "authors",
    "email",
    "revnumber",
    "revdate",
    "revremark",
];

/// Changes the title and those attributes that are different.
fn splice_header(
    header: &str,
    title: Option<&SourceBlock>,
    new_title: Option<&Paragraph>,
    old: &Metadata,
    new: &Metadata,
    line_break: &str,
) -> String {
    static ATTRIBUTE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^:!?(\w[^:!]*)!?:(?:\s|$)").unwrap());

    let write_attribute = |name: &str| {
        let mut output = String::new();
        if let Some(value) = new.get(name) {
            let mut metadata = Metadata::new();
            metadata.insert(name.to_string(), value.clone());
            write_attributes(&mut output, &metadata);
        }
        with_line_breaks(output, line_break)
    };
    let is_changed = |name: &str| old.get(name) != new.get(name);

    // The lines about the author need a title above them.
    let mut lines: Vec<(&str, Option<String>, bool)> = Vec::new();
    let mut position = 0;
    let mut has_title = false;
    let mut in_comment = false;
    let mut in_attribute = false;
    for line in header.split_inclusive('\n') {
        let start = position;
        position += line.len();
        let text = line.trim_end();
        let is_title = title.is_some_and(|title| title.range.start == start);
        let mut name = None;
        let mut is_author = false;
        if text.starts_with("////") {
            in_comment = !in_comment;
        } else if in_comment || text.is_empty() || is_comment(line) || is_directive(line) {
        } else if in_attribute {
            // The value goes on.
            name = lines.last().and_then(|line| line.1.clone());
            in_attribute = text.ends_with('\\');
        } else if let Some(captures) = ATTRIBUTE.captures(text) {
            name = Some(captures[1].to_string());
            in_attribute = text.ends_with(" \\");
        } else {
            is_author = has_title && !is_title;
        }
        has_title |= is_title;
        lines.push((line, name, is_author));
    }

    let has_attribute = |name: &str| {
        let mut names = lines.iter().filter_map(|line| line.1.as_deref());
        names.any(|other| other == name)
    };
    let from_author_line = |name: &str| AUTHOR_KEYS.contains(&name) && !has_attribute(name);
    let has_author_lines = lines.iter().any(|line| line.2);
    let drop_author_lines = has_author_lines
        && (new_title.is_none()
            || AUTHOR_KEYS
                .iter()
                .any(|name| from_author_line(name) && is_changed(name)));

    // What is new comes last, but not inside of a condition.
    let added: String = new
        .iter()
        .filter(|(name, _)| {
            !has_attribute(name)
                && (is_changed(name) || (drop_author_lines && from_author_line(name)))
        })
        .map(|(name, _)| write_attribute(name))
        .collect();
    let mut last = None;
    let mut depth = 0;
    for (idx, (line, name, is_author)) in lines.iter().enumerate() {
        depth += condition_depth(line);
        let is_title = title.is_some() && last.is_none() && !is_comment(line) && name.is_none();
        if depth == 0 && (name.is_some() || *is_author || is_title) {
            last = Some(idx);
        }
    }

    let mut output = String::new();
    let title_text = |content: &[Span]| render_line(content);
    if title.is_none() {
        if let Some(title) = new_title {
            output.push_str(&format!("= {}{line_break}", title_text(title.content())));
        }
    }
    if last.is_none() {
        output.push_str(&added);
    }
    position = 0;
    let mut written: Option<&str> = None;
    for (idx, (line, name, is_author)) in lines.iter().enumerate() {
        let start = position;
        position += line.len();
        match (title, name) {
            (Some(title), _) if title.range.start == start => {
                if let Some(new_title) = new_title {
                    let content = title.content.clone();
                    if content.is_empty() {
                        let title = title_text(new_title.content());
                        output.push_str(&format!("= {title}{line_break}"));
                        continue;
                    }
                    output.push_str(&header[start..content.start]);
                    output.push_str(&title_text(new_title.content()));
                    output.push_str(&header[content.end..position]);
                }
            }
            (_, Some(name)) if is_changed(name) => {
                // An attribute can be set more than once.
                if written != Some(name) {
                    output.push_str(&write_attribute(name));
                    written = Some(name);
                }
            }
            _ if *is_author && drop_author_lines => {}
            _ => output.push_str(line),
        }
        if last == Some(idx) && !added.is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push_str(line_break);
            }
            output.push_str(&added);
        }
    }
    if output.trim().is_empty() {
        output.clear();
    }
    output
}

/// Makes `blocks` refer to the paragraphs that come after the first `count`.
fn rebase(blocks: &[SourceBlock], count: usize) -> Vec<SourceBlock> {
    let mut blocks = blocks.to_vec();
    for block in &mut blocks {
        block.paragraphs.start -= count;
        block.paragraphs.end -= count;
    }
    blocks
}

#[derive(Default)]
struct AsciidocSyntax {
    context: Context,
}

impl Syntax for AsciidocSyntax {
    fn render(&self, paragraph: &Paragraph, _prefix: &str) -> io::Result<String> {
        let mut output = String::new();
        write_block(&mut output, paragraph, self.context);
        Ok(output)
    }

    fn splice_inside(
        &self,
        source: &str,
        block: &SourceBlock,
        old: &Paragraph,
        new: &Paragraph,
    ) -> io::Result<Option<String>> {
        match (&block.inner, old, new) {
            (
                Inner::Blocks(blocks),
                Paragraph::Quote { children: old },
                Paragraph::Quote { children: new },
            ) => self.splice_quote(source, block, blocks, old, new),
            (
                Inner::Items(items),
                Paragraph::UnorderedList { entries: old },
                Paragraph::UnorderedList { entries: new },
            )
            | (
                Inner::Items(items),
                Paragraph::OrderedList { entries: old },
                Paragraph::OrderedList { entries: new },
            ) => self.splice_list(source, &block.range, items, old, new),
            (
                Inner::Items(items),
                Paragraph::Checklist { items: old },
                Paragraph::Checklist { items: new },
            ) => self.splice_checklist(source, &block.range, items, old, new),
            (
                Inner::Definitions(items),
                Paragraph::DefinitionList { items: old },
                Paragraph::DefinitionList { items: new },
            ) => self.splice_definitions(source, &block.range, items, old, new),
            (Inner::Rows(rows), Paragraph::Table { rows: old }, Paragraph::Table { rows: new }) => {
                splice_table(source, &block.range, rows, old, new)
            }
            (_, Paragraph::CodeBlock { .. }, Paragraph::CodeBlock { content, .. }) => {
                Ok(splice_code_block(source, block, content))
            }
            _ if old.is_leaf() && new.is_leaf() => Ok(splice_text(source, block, old, new)),
            _ => Ok(None),
        }
    }

    fn has_groups(&self) -> bool {
        true
    }

    fn splice_group(
        &self,
        source: &str,
        block: &SourceBlock,
        old: &[Paragraph],
        new: &[Paragraph],
    ) -> io::Result<Option<String>> {
        let (Inner::Titled { title, body }, [old_title, old_body]) = (&block.inner, old) else {
            return Ok(None);
        };
        let (new_title, new_body) = match new {
            [title, body] => (Some(title), body),
            [body] if similarity(old_body, body) >= similarity(old_title, body) => (None, body),
            _ => return Ok(None),
        };

        let body = if old_body == new_body {
            source[block.range.clone()].to_string()
        } else {
            match self.splice_inside(source, body, old_body, new_body)? {
                Some(body) => body,
                None => return Ok(None),
            }
        };
        // Whatever has changed in the body comes after the title.
        let place = |position: usize| position - block.range.start;
        let new_title = match new_title {
            Some(title) if title == old_title => return Ok(Some(body)),
            Some(title) => title,
            None => {
                let line = line_around(source, title.start);
                let start = place(line.start.max(block.range.start));
                let end = place(line.end);
                let end = end + body[end..].find('\n').map_or(0, |at| at + 1);
                return Ok(Some(format!("{}{}", &body[..start], &body[end..])));
            }
        };
        let [span] = new_title.content() else {
            return Ok(None);
        };
        if span.style != InlineStyle::Bold || !matches!(new_title, Paragraph::Text { .. }) {
            return Ok(None);
        }
        let mut content = span.children.clone();
        if !span.text.is_empty() {
            content.insert(0, Span::new_text(&span.text));
        }
        let text = render_line(&content);
        // Such a line would be a delimiter or a list item.
        let guard = if text.starts_with(['.', ' ']) {
            EMPTY
        } else {
            ""
        };
        Ok(Some(format!(
            "{}{guard}{text}{}",
            &body[..place(title.start)],
            &body[place(title.end)..]
        )))
    }

    fn adapt(&self, text: &str, gaps: &str) -> String {
        // Open blocks have no equivalent in the document, but there can't be any
        // sections in them.
        let is_enclosed = gaps.lines().filter(|line| line.trim_end() == "--").count() % 2 == 1;
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let is_attribute = line.starts_with(['[', '.']);
            if !is_enclosed || line.starts_with("[discrete") || !is_attribute {
                break;
            }
            start += line.len();
        }
        if !is_enclosed || heading_marker(&text[start..]).is_none() {
            return text.to_string();
        }
        let line_break = if text.contains('\r') { "\r\n" } else { "\n" };
        format!("{}[discrete]{line_break}{}", &text[..start], &text[start..])
    }

    fn separates(&self, gap: &str) -> bool {
        visible_lines(gap).any(|line| !line.trim().is_empty())
    }

    fn ends_block(&self, gap: &str) -> Option<bool> {
        // The gap starts at the end of a line, and ends at the start of another one.
        let end = gap.rfind('\n').unwrap_or(0);
        let line = visible_lines(&gap[..end]).nth(1);
        Some(line.is_some_and(|line| line.trim().is_empty() || interrupts_text(line)))
    }

    fn needs_blank_line(
        &self,
        (previous, _): (&Paragraph, &str),
        (_, next_source): (&Paragraph, &str),
    ) -> bool {
        // Everything else that can have something directly below it is still the
        // same, or has delimiters.
        is_list(previous) && !interrupts_text(next_source)
    }

    fn separator(
        &self,
        (previous, _): (&Paragraph, &str),
        (next, next_source): (&Paragraph, &str),
    ) -> Option<&'static str> {
        // An indented block below a list belongs to the last item.
        let continues_item = next_source.starts_with([' ', '\t']);
        // Attributes start a new list, too.
        let continues_list = is_list(next) && !next_source.starts_with('[');
        (is_list(previous) && (continues_list || continues_item)).then_some("//-")
    }
}

/// Whether a line ends the text above it.
fn interrupts_text(line: &str) -> bool {
    static INTERRUPTION: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"^(?:\[.*\]|-{4,}|={4,}|_{4,}|\*{4,}|\.{4,}|--|[|,:!]===)\s*$").unwrap()
    });
    INTERRUPTION.is_match(line)
}

/// The `==` in front of a heading, with the space after it.
fn heading_marker(line: &str) -> Option<&str> {
    static MARKER: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:={1,6}|#{1,6})[ \t]+").unwrap());
    MARKER.find(line).map(|found| found.as_str())
}

/// Replaces the text of a paragraph or heading.
fn splice_text(
    source: &str,
    block: &SourceBlock,
    old: &Paragraph,
    new: &Paragraph,
) -> Option<String> {
    let SourceBlock { range, content, .. } = block;
    if content.is_empty() {
        return None;
    }
    let line_start = line_around(source, content.start).start.max(range.start);
    let attributes = &source[range.start..line_start];
    let start = &source[line_start..content.start];
    let end = &source[content.end..range.end];
    let text = |text: String| with_line_breaks(text, line_break(source));

    if let Some(marker) = heading_marker(start) {
        let level = |paragraph: &Paragraph| match paragraph {
            Paragraph::Header2 { .. } => Some(1),
            Paragraph::Header3 { .. } => Some(2),
            Paragraph::Header4 { .. } => Some(3),
            Paragraph::Header5 { .. } => Some(4),
            Paragraph::Header6 { .. } => Some(5),
            _ => None,
        };
        let line = render_line(new.content());
        if old.paragraph_type() == new.paragraph_type() {
            return Some(format!("{attributes}{marker}{line}{end}"));
        }
        // The level can be relative to an offset.
        let change = level(new)? - level(old)?;
        let length = marker.trim_end().len() as i32 + change;
        let marker = marker[..1].repeat(usize::try_from(length).ok()?);
        return Some(format!("{attributes}{marker} {line}"));
    }
    if old.paragraph_type() != new.paragraph_type() {
        return None;
    }
    let new = text(render_text(new.content()));
    Some(format!("{attributes}{start}{new}{end}"))
}

/// Finds the lines around the content of a delimited block. The second one can be
/// missing, in which case the block goes on until the end of what it is in.
fn delimiters(source: &str, range: &Range<usize>) -> Option<(Range<usize>, Range<usize>)> {
    static DELIMITER: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"^(?:-{4,}|={4,}|_{4,}|\*{4,}|\.{4,}|~{4,}|--|`{3,}[^`]*)$").unwrap()
    });
    let mut position = range.start;
    let opening = loop {
        let line = line_around(source, position);
        let text = source[line.clone()].trim_end();
        if DELIMITER.is_match(text) {
            break line;
        }
        // In front of it, there is nothing but attributes and the title.
        if !(text.is_empty() || text.starts_with(['[', '.']) || is_comment(text)) {
            return None;
        }
        position = line.end + source[line.end..range.end].find('\n')? + 1;
    };
    let mut text = source[opening.clone()].trim_end();
    if text.starts_with('`') {
        text = &text[..text.len() - text.trim_start_matches('`').len()];
    }
    let closing = line_around(source, range.end);
    let is_closed = closing.start > opening.end && source[closing.clone()].trim_end() == text;
    let closing = if is_closed {
        closing
    } else {
        range.end..range.end
    };
    Some((opening, closing))
}

/// Replaces what is between the delimiters of a code block, and keeps everything
/// around it, such as the name of the language.
fn splice_code_block(source: &str, block: &SourceBlock, new: &[Span]) -> Option<String> {
    let range = &block.range;
    let line_break = line_break(source);
    let mut lines = code_lines(new);
    restore_includes(&source[range.clone()], &mut lines);

    let (attributes, opening, closing) = match delimiters(source, range) {
        Some((_, closing)) if closing.is_empty() => return None,
        Some((opening, closing)) => {
            let old = source[closing.clone()].trim_end();
            let language = source[opening.clone()].trim_end()[old.len()..].to_string();
            let mut closing = unique_delimiter(old, &lines);
            if old == "--" && closing != old {
                closing = unique_delimiter("----", &lines);
            }
            let attributes = &source[range.start..opening.start.max(range.start)];
            (attributes, format!("{closing}{language}"), closing)
        }
        None if block.content.is_empty() => return None,
        None => {
            let content = line_around(source, block.content.start);
            let attributes = &source[range.start..content.start.max(range.start)];
            if attributes.is_empty() {
                return None;
            }
            let is_simple = |line: &String| {
                line.starts_with(|ch: char| ch.is_alphanumeric() || "$\"'(<{".contains(ch))
            };
            // Without its indentation, a literal paragraph would be an ordinary one.
            let is_indented = source[block.content.start..].starts_with([' ', '\t']);
            if !is_indented && !lines.is_empty() && lines.iter().all(is_simple) {
                return Some(format!("{attributes}{}", lines.join(line_break)));
            }
            let delimiter = unique_delimiter("----", &lines);
            (attributes, delimiter.clone(), delimiter)
        }
    };
    let mut output = format!("{attributes}{opening}{line_break}");
    for line in lines {
        output.push_str(&line);
        output.push_str(line_break);
    }
    output.push_str(&closing);
    Some(output)
}

/// Files that would be included are read as links to them.
fn restore_includes(source: &str, lines: &mut [String]) {
    let includes = source.lines().filter_map(|line| {
        let (target, _) = line.strip_prefix("include::")?.split_once('[')?;
        Some((format!("link:{target}[role=include]"), line.trim_end()))
    });
    let mut position = 0;
    for (link, include) in includes {
        if let Some(at) = lines[position..].iter().position(|line| *line == link) {
            lines[position + at] = include.to_string();
            position += at + 1;
        }
    }
}

/// The part of a list item in front of its text.
fn marker<'a>(source: &'a str, range: &Range<usize>) -> &'a str {
    let text = &source[range.clone()];
    let end = text.find([' ', '\t', '\r', '\n']).unwrap_or(text.len());
    &text[..end]
}

/// How the items of a list are set apart.
struct ItemStyle {
    marker: String,
    /// The space between the marker and the text.
    space: String,
    /// What is between two items.
    gap: String,
}

impl ItemStyle {
    /// New items look like the first one.
    fn of<'a>(source: &str, mut items: impl Iterator<Item = &'a Range<usize>>) -> Option<Self> {
        let first = items.next()?;
        let marker = marker(source, first).to_string();
        let rest = &source[first.start + marker.len()..first.end];
        let space = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let line_start = line_around(source, first.start).start;
        let indentation = &source[line_start..first.start];
        let indentation = if indentation.trim().is_empty() {
            indentation
        } else {
            ""
        };

        let mut end = first.end;
        let is_loose = items.any(|item| {
            let gap = &source[end..item.start];
            end = item.end;
            gap.matches('\n').count() > 1 && gap.trim().is_empty()
        });
        let line_breaks = line_break(source).repeat(if is_loose { 2 } else { 1 });
        Some(Self {
            marker,
            space: match &rest[..space] {
                "" => " ".to_string(),
                space => space.to_string(),
            },
            gap: format!("{line_breaks}{indentation}"),
        })
    }

    /// The marker for the item at the given place. Usually it's the same for all.
    fn marker_at(&self, index: usize, step: usize) -> String {
        let (start, end) = match self.marker.strip_prefix('<') {
            Some(_) => ("<", ">"),
            None => ("", "."),
        };
        let number = self.marker.strip_prefix(start);
        let number = number.and_then(|number| number.strip_suffix(end));
        match number.and_then(|number| number.parse::<usize>().ok()) {
            Some(first) => format!("{start}{}{end}", first + index * step),
            None => self.marker.clone(),
        }
    }
}

impl AsciidocSyntax {
    /// The syntax for everything in the items of a list with the given marker.
    fn in_list(&self, marker: &str) -> Self {
        let mut context = self.context;
        context.is_nested = true;
        let is_all = |ch: char| marker.chars().all(|other| other == ch);
        if let Some(idx) = DEFINITION_MARKERS.iter().position(|other| *other == marker) {
            context.definitions = context.definitions.max(idx + 1);
        } else if is_all('*') {
            context.bullets = context.bullets.max(marker.len());
        } else if is_all('.') {
            context.numbers = context.numbers.max(marker.len());
        }
        Self { context }
    }

    /// The syntax for everything between two delimiters.
    fn in_block(&self, delimiter: &str) -> Self {
        let mut quotes = self.context.quotes;
        if delimiter.starts_with('_') {
            quotes = quotes.max(delimiter.len() - 3);
        }
        Self {
            context: Context {
                quotes,
                is_nested: true,
                is_in_open_block: self.context.is_in_open_block || delimiter == "--",
                ..Context::default()
            },
        }
    }

    fn splice_quote(
        &self,
        source: &str,
        block: &SourceBlock,
        blocks: &[SourceBlock],
        old: &[Paragraph],
        new: &[Paragraph],
    ) -> io::Result<Option<String>> {
        let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
            return Ok(None);
        };
        let Some((opening, closing)) = delimiters(source, &block.range) else {
            return Ok(splice_quoted_text(source, block, blocks, old, new));
        };
        // The label of an admonition and the source of a quote are elsewhere.
        let (start, end) = (first.paragraphs.start, old.len() - last.paragraphs.end);
        if new.len() <= start + end
            || new[..start] != old[..start]
            || new[new.len() - end..] != old[old.len() - end..]
        {
            return Ok(None);
        }
        let syntax = self.in_block(source[opening.clone()].trim_end());
        let content = splice_delimited(
            source,
            &opening,
            &closing,
            &rebase(blocks, start),
            &old[start..old.len() - end],
            &new[start..new.len() - end],
            &syntax,
        )?;
        Ok(Some(format!(
            "{}{content}{}",
            &source[block.range.start..opening.start],
            &source[closing.end.min(block.range.end)..block.range.end]
        )))
    }

    fn splice_list(
        &self,
        source: &str,
        range: &Range<usize>,
        items: &[SourceItem],
        old: &[Vec<Paragraph>],
        new: &[Vec<Paragraph>],
    ) -> io::Result<Option<String>> {
        let ranges: Vec<_> = items.iter().map(|item| item.range.clone()).collect();
        let Some(style) = ItemStyle::of(source, ranges.iter()) else {
            return Ok(None);
        };
        if items.len() != old.len() || new.is_empty() {
            return Ok(None);
        }
        let syntax = self.in_list(&style.marker);
        // The numbers of callouts refer to those in a code block, and in some lists
        // all of the numbers are the same.
        let step = match ranges.get(1) {
            Some(second) if marker(source, second) == style.marker => 0,
            _ => 1,
        };
        let renumber = |text: String, old: usize, new: usize| {
            let old = style.marker_at(old, step);
            if !style.marker.starts_with('<') && text.starts_with(&old) {
                format!("{}{}", style.marker_at(new, step), &text[old.len()..])
            } else {
                text
            }
        };
        let render = |entry: &[Paragraph], index: usize| {
            let marker = format!("{}{}", style.marker_at(index, step), &style.space[1..]);
            let mut output = String::new();
            write_item(&mut output, &marker, entry, syntax.context);
            finish(output, source)
        };

        let units: Vec<_> = (0..items.len()).map(|index| index..index + 1).collect();
        let ops = plan(&units, old, new, &|old, new| entry_similarity(old, new));
        let mut write = |op: &Op, index: usize| match *op {
            Op::Keep(item) | Op::Move(item) | Op::Delete(item) => {
                let text = source[ranges[item].clone()].to_string();
                Ok(renumber(text, item, index))
            }
            Op::Replace(item, entry) => {
                let SourceItem {
                    range,
                    content,
                    checkbox,
                    blocks,
                } = &items[item];
                let (old, new) = (&old[item], &new[entry]);
                let checkbox = checkbox.as_ref();
                let text =
                    syntax.splice_item(source, range, content, checkbox, blocks, old, new)?;
                Ok(match text {
                    Some(text) => renumber(text, item, index),
                    None => render(new, index),
                })
            }
            Op::Insert(entry) => Ok(render(&new[entry], index)),
        };
        join_items(source, range, &ranges, &style.gap, ops, &mut write).map(Some)
    }

    /// Writes the text of an item and the blocks attached to it. `content` is the
    /// place of the text, if there is any.
    #[allow(clippy::too_many_arguments)]
    fn splice_item(
        &self,
        source: &str,
        range: &Range<usize>,
        content: &Range<usize>,
        checkbox: Option<&Range<usize>>,
        blocks: &[SourceBlock],
        old: &[Paragraph],
        new: &[Paragraph],
    ) -> io::Result<Option<String>> {
        let starts_with_text = matches!(new.first(), Some(Paragraph::Text { .. }));
        // The old text may be gone, or there's something in front of it now.
        let is_detached = !content.is_empty() && !starts_with_text && checkbox.is_none();
        let has_text = !content.is_empty() && !is_detached;
        let Some(first) = blocks.first() else {
            return Ok(None);
        };
        let mut output;
        let position;
        if has_text {
            let (Some(Paragraph::Text { content: old }), Some(Paragraph::Text { content: new })) =
                (old.first(), new.first())
            else {
                return Ok(None);
            };
            let (start, old, new) = match checkbox {
                // The document has the checkbox as a text of its own.
                Some(_) if old.first() == new.first() => (content.start, &old[1..], &new[1..]),
                Some(checkbox) => (checkbox.start, &old[..], &new[..]),
                None => (content.start, &old[..], &new[..]),
            };
            output = source[range.start..start].to_string();
            if old == new {
                output.push_str(&source[content.clone()]);
            } else {
                output.push_str(&with_line_breaks(
                    render_attached_text(new),
                    line_break(source),
                ));
            }
            position = content.end;
        } else if is_detached {
            // Terms are fine without anything next to them.
            let before = source[range.start..content.start].trim_end();
            output = match before.ends_with([':', ';']) {
                true => before.to_string(),
                false => format!("{before} {EMPTY}"),
            };
            position = content.start;
        } else {
            position = line_around(source, range.start).end;
            if position > first.range.start {
                return Ok(None);
            }
            output = source[range.start..position].to_string();
        }

        let skip = usize::from(has_text);
        let attached = self.splice_attached(
            source,
            position..range.end,
            !is_detached,
            &rebase(&blocks[skip..], skip),
            &old[skip..],
            &new[skip..],
        )?;
        output.push_str(&attached);
        Ok(Some(output))
    }

    /// Writes everything that comes after the text of an item. Those blocks are
    /// attached with a `+`, except for a list directly below the text. `keeps_text`
    /// tells whether that text is still in front of the first block.
    fn splice_attached(
        &self,
        source: &str,
        range: Range<usize>,
        keeps_text: bool,
        blocks: &[SourceBlock],
        old: &[Paragraph],
        new: &[Paragraph],
    ) -> io::Result<String> {
        // The blocks inside of an open block are among the paragraphs of the item.
        let mut units = Vec::new();
        let mut block_of_unit = Vec::new();
        for (idx, block) in blocks.iter().enumerate() {
            match &block.inner {
                Inner::Group(children) => {
                    for child in children {
                        let start = block.paragraphs.start;
                        units.push(child.paragraphs.start + start..child.paragraphs.end + start);
                        block_of_unit.push(idx);
                    }
                }
                _ => {
                    units.push(block.paragraphs.clone());
                    block_of_unit.push(idx);
                }
            }
        }
        let ops = group(plan(&units, old, new, &similarity), &units, old, new);

        // For each part of the output, the block it belongs to and its paragraphs.
        struct Part {
            block: Option<usize>,
            new: Range<usize>,
            text: Option<String>,
        }
        let mut parts: Vec<Part> = Vec::new();
        let mut next = 0;
        for (op, count) in ops {
            let (unit, count) = match op {
                Op::Keep(unit) => (Some(unit), units[unit].len()),
                Op::Move(unit) => (None, units[unit].len()),
                Op::Delete(unit) => (Some(unit), 0),
                Op::Replace(unit, _) => (Some(unit), count),
                Op::Insert(_) => (None, 1),
            };
            let paragraphs = next..next + count;
            next += count;
            let block = unit.map(|unit| block_of_unit[unit]);
            let previous = parts.last_mut();
            let is_open = |idx: usize| matches!(blocks[idx].inner, Inner::Group(_));
            match (block, previous) {
                // Everything directly behind a part of an open block goes there, too.
                (
                    block,
                    Some(Part {
                        block: Some(idx),
                        new,
                        ..
                    }),
                ) if is_open(*idx) && block.is_none_or(|block| block == *idx) => {
                    new.end = paragraphs.end;
                }
                _ => {
                    let text = match op {
                        Op::Move(unit) if !is_open(block_of_unit[unit]) => {
                            let block = &blocks[block_of_unit[unit]];
                            Some(source[block.range.clone()].to_string())
                        }
                        _ => None,
                    };
                    parts.push(Part {
                        block,
                        new: paragraphs,
                        text,
                    });
                }
            }
        }

        let line_break = line_break(source);
        let mut output = String::new();
        let mut position = range.start;
        // Whatever else is in the source.
        let mut extras = String::new();
        // How many lists are open, now and at the same place in the source.
        let mut depth = 0;
        let mut old_depth = keeps_text.then_some(0);
        let mut is_first = true;
        // Where the last list starts, along with the gap in front of it, if it can't be
        // followed by anything as it is.
        let mut list_start: Option<(usize, usize)> = None;
        let mut had_open_list = false;
        let needs_open_block = |paragraphs: &[Paragraph]| {
            let mut last = paragraphs.last().into_iter();
            last.any(|last| needs_open_block(last, self.context))
        };
        for part in parts {
            let mut texts: Vec<(String, usize)> = Vec::new();
            let new_paragraphs = &new[part.new.clone()];
            let depth_after = |new: &[Paragraph]| new.last().map_or(0, list_depth);
            let mut gap = None;
            let mut is_in_place = false;
            if let Some(idx) = part.block {
                let block = &blocks[idx];
                let source_gap = &source[position..block.range.start];
                position = block.range.end;
                let old = &old[block.paragraphs.clone()];
                if new_paragraphs.is_empty() {
                    extras.push_str(&extra_lines(source_gap, line_break));
                    old_depth = None;
                    continue;
                }
                let text = if old == new_paragraphs {
                    Some(source[block.range.clone()].to_string())
                } else {
                    self.splice_block(source, block, old, new_paragraphs)?
                };
                let is_reachable = list_start.is_none() || had_open_list;
                if old_depth == Some(depth) && extras.is_empty() && is_reachable {
                    gap = Some(source_gap.to_string());
                } else {
                    extras.push_str(&extra_lines(source_gap, line_break));
                }
                let is_open = matches!(block.inner, Inner::Group(_));
                let depth = if is_open {
                    0
                } else {
                    depth_after(new_paragraphs)
                };
                texts.extend(text.map(|text| (text, depth)));
                is_in_place = !texts.is_empty();
                old_depth = Some(if is_open { 0 } else { depth_after(old) });
                had_open_list = needs_open_block(old);
            } else {
                texts.extend(part.text.map(|text| (text, depth_after(new_paragraphs))));
            }
            let mut rest = new_paragraphs;
            if let (true, Some(idx), [first, others @ ..]) =
                (texts.is_empty(), part.block, new_paragraphs)
            {
                // Without the title, there might be a way.
                let block = &blocks[idx];
                let old = &old[block.paragraphs.clone()];
                if let Some(text) = self.splice_group(source, block, old, others)? {
                    let mut title = String::new();
                    write_block(&mut title, first, self.context);
                    texts.push((finish(title, source), 0));
                    texts.push((text, depth_after(others)));
                    rest = &[];
                }
            }
            if texts.is_empty() {
                for paragraph in rest {
                    let mut text = String::new();
                    write_block(&mut text, paragraph, self.context);
                    texts.push((finish(text, source), list_depth(paragraph)));
                }
            }
            // A list can be directly below the text of the item, but not below that of
            // any other paragraph.
            if !is_in_place || (part.block == Some(0) && !keeps_text) {
                gap = None;
                old_depth = None;
            }
            let is_open_block = part
                .block
                .is_some_and(|idx| matches!(blocks[idx].inner, Inner::Group(_)));
            let is_unreachable = !is_open_block && needs_open_block(new_paragraphs);
            for (text, depth_after) in texts {
                let gap_start = output.len();
                match gap.take() {
                    Some(gap) => output.push_str(&gap),
                    None => {
                        if let Some((gap, start)) = list_start.take() {
                            let list = output.split_off(start);
                            if list.lines().all(|line| line != "--") {
                                output.truncate(gap);
                                output.push_str(&format!(
                                    "{line_break}+{line_break}--{line_break}{list}{line_break}--"
                                ));
                                depth = 0;
                            } else {
                                output.push_str(&list);
                            }
                        }
                        output.push_str(&std::mem::take(&mut extras));
                        let is_nested_list =
                            is_first && !is_open_block && text.trim_start().starts_with(is_marker);
                        let is_list = new_paragraphs.first().is_some_and(is_list);
                        output.push_str(line_break);
                        if !(is_nested_list && is_list) {
                            output.push_str(&line_break.repeat(depth));
                            output.push('+');
                            output.push_str(line_break);
                        }
                    }
                }
                list_start = is_unreachable.then_some((gap_start, output.len()));
                output.push_str(&text);
                depth = depth_after;
                is_first = false;
            }
        }
        extras.push_str(&extra_lines(&source[position..range.end], line_break));
        output.push_str(&extras);
        Ok(output)
    }

    /// Writes an edited block, no matter how many paragraphs are in it.
    fn splice_block(
        &self,
        source: &str,
        block: &SourceBlock,
        old: &[Paragraph],
        new: &[Paragraph],
    ) -> io::Result<Option<String>> {
        if let Inner::Group(children) = &block.inner {
            let Some((opening, closing)) = delimiters(source, &block.range) else {
                return Ok(None);
            };
            let syntax = self.in_block("--");
            let content =
                splice_delimited(source, &opening, &closing, children, old, new, &syntax)?;
            let attributes = &source[block.range.start..opening.start.max(block.range.start)];
            return Ok(Some(format!("{attributes}{content}")));
        }
        match (old, new) {
            ([old], [new]) => self.splice_inside(source, block, old, new),
            ([_], _) => Ok(None),
            _ => self.splice_group(source, block, old, new),
        }
    }

    fn splice_checklist(
        &self,
        source: &str,
        range: &Range<usize>,
        items: &[SourceItem],
        old: &[ChecklistItem],
        new: &[ChecklistItem],
    ) -> io::Result<Option<String>> {
        let ranges: Vec<_> = items.iter().map(|item| item.range.clone()).collect();
        let Some(style) = ItemStyle::of(source, ranges.iter()) else {
            return Ok(None);
        };
        if items.len() != old.len() || new.is_empty() {
            return Ok(None);
        }
        let syntax = self.in_list(&style.marker);
        let level = syntax.context.bullets + 1;
        let render = |item: &ChecklistItem| {
            let state = if item.checked { 'x' } else { ' ' };
            let text = render_attached_text(&item.content);
            let mut output = format!("{}{}[{state}] {text}\n", style.marker, style.space);
            write_checklist(&mut output, &item.children, level);
            finish(output, source)
        };

        let units: Vec<_> = (0..items.len()).map(|index| index..index + 1).collect();
        let ops = plan(&units, old, new, &checklist_similarity);
        let mut write = |op: &Op, _| match *op {
            Op::Keep(item) | Op::Move(item) | Op::Delete(item) => {
                Ok(source[ranges[item].clone()].to_string())
            }
            Op::Replace(item, new_item) => {
                let new = &new[new_item];
                let text = syntax.splice_task(source, &items[item], &old[item], new)?;
                Ok(text.unwrap_or_else(|| render(new)))
            }
            Op::Insert(new_item) => Ok(render(&new[new_item])),
        };
        join_items(source, range, &ranges, &style.gap, ops, &mut write).map(Some)
    }

    fn splice_task(
        &self,
        source: &str,
        item: &SourceItem,
        old: &ChecklistItem,
        new: &ChecklistItem,
    ) -> io::Result<Option<String>> {
        let Some(checkbox) = &item.checkbox else {
            return Ok(None);
        };
        if item.content.is_empty() {
            return Ok(None);
        }
        let mut output = source[item.range.start..checkbox.start].to_string();
        output.push_str(match (old.checked == new.checked, new.checked) {
            (true, _) => &source[checkbox.clone()],
            (false, true) => "[x]",
            (false, false) => "[ ]",
        });
        output.push_str(&source[checkbox.end..item.content.start]);
        if old.content == new.content {
            output.push_str(&source[item.content.clone()]);
        } else {
            let text = render_attached_text(&new.content);
            output.push_str(&with_line_breaks(text, line_break(source)));
        }

        let end = item.content.end;
        if old.children == new.children {
            output.push_str(&source[end..item.range.end]);
        } else if new.children.is_empty() {
            // Nothing is left below the text.
        } else if old.children.is_empty() {
            let mut children = String::new();
            write_checklist(&mut children, &new.children, self.context.bullets + 1);
            output.push_str(line_break(source));
            output.push_str(&finish(children, source));
        } else {
            let [children] = item.blocks.as_slice() else {
                return Ok(None);
            };
            let Inner::Items(items) = &children.inner else {
                return Ok(None);
            };
            let (old, new) = (&old.children, &new.children);
            let Some(list) = self.splice_checklist(source, &children.range, items, old, new)?
            else {
                return Ok(None);
            };
            output.push_str(&source[end..children.range.start]);
            output.push_str(&list);
            output.push_str(&source[children.range.end..item.range.end]);
        }
        Ok(Some(output))
    }

    fn splice_definitions(
        &self,
        source: &str,
        range: &Range<usize>,
        items: &[SourceDefinition],
        old: &[DefinitionItem],
        new: &[DefinitionItem],
    ) -> io::Result<Option<String>> {
        let ranges: Vec<_> = items.iter().map(|item| item.range.clone()).collect();
        let (Some(style), Some(first)) = (
            ItemStyle::of(source, ranges.iter()),
            items.first().and_then(|item| item.terms.first()),
        ) else {
            return Ok(None);
        };
        if items.len() != old.len() || new.is_empty() {
            return Ok(None);
        }
        let marker = marker(source, &(first.end..range.end)).to_string();
        let Some(depth) = DEFINITION_MARKERS.iter().position(|other| *other == marker) else {
            return Ok(None);
        };
        let context = Context {
            definitions: depth,
            ..self.context
        };
        let syntax = self.in_list(&marker);
        let render = |item: &DefinitionItem| {
            let mut output = String::new();
            write_definition_list(&mut output, std::slice::from_ref(item), context);
            finish(output, source)
        };

        let score = |old: &DefinitionItem, new: &DefinitionItem| {
            let terms = |item: &DefinitionItem| -> String {
                item.terms.iter().map(|term| plain_text(term)).collect()
            };
            text_similarity(&terms(old), &terms(new))
                + entry_similarity(&old.definition, &new.definition)
        };
        let units: Vec<_> = (0..items.len()).map(|index| index..index + 1).collect();
        let ops = plan(&units, old, new, &score);
        let mut write = |op: &Op, _| match *op {
            Op::Keep(item) | Op::Move(item) | Op::Delete(item) => {
                Ok(source[ranges[item].clone()].to_string())
            }
            Op::Replace(item, new_item) => {
                let new = &new[new_item];
                let text = syntax.splice_definition(source, &items[item], &old[item], new)?;
                Ok(text.unwrap_or_else(|| render(new)))
            }
            Op::Insert(new_item) => Ok(render(&new[new_item])),
        };
        join_items(source, range, &ranges, &style.gap, ops, &mut write).map(Some)
    }

    fn splice_definition(
        &self,
        source: &str,
        item: &SourceDefinition,
        old: &DefinitionItem,
        new: &DefinitionItem,
    ) -> io::Result<Option<String>> {
        let SourceDefinition {
            range,
            terms,
            blocks,
        } = item;
        if terms.len() != old.terms.len() || new.terms.len() != old.terms.len() {
            return Ok(None);
        }
        let mut output = if old.definition == new.definition {
            source[range.clone()].to_string()
        } else {
            if new.definition.is_empty() {
                return Ok(None);
            }
            let text = match (blocks.first(), old.definition.first()) {
                (Some(block), Some(Paragraph::Text { .. })) => block.content.clone(),
                _ => 0..0,
            };
            // The text comes after the last of the terms.
            let start = terms.last().map_or(range.start, |term| term.end);
            let start = line_around(source, start).start.max(range.start);
            let (old, new) = (&old.definition, &new.definition);
            let rest = start..range.end;
            match self.splice_item(source, &rest, &text, None, blocks, old, new)? {
                Some(text) => format!("{}{text}", &source[range.start..start]),
                None => return Ok(None),
            }
        };
        // Whatever has changed until now comes after the terms.
        for ((term, old), new) in terms.iter().zip(&old.terms).zip(&new.terms).rev() {
            if old != new {
                let place = term.start - range.start..term.end - range.start;
                output.replace_range(place, &guard_line(&render_line(new)));
            }
        }
        Ok(Some(output))
    }
}

/// The lines that are there no matter what the conditional directives say.
fn visible_lines(gap: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0;
    gap.lines().filter(move |line| {
        let was_inside = depth > 0;
        depth += condition_depth(line);
        !was_inside && !is_directive(line)
    })
}

/// Whether a line can start with the character if it is an item of a list.
fn is_marker(ch: char) -> bool {
    !matches!(ch, '[' | '/')
}

/// Those lines between two attached blocks that are not about attaching them, such
/// as comments. Each of them starts with a line break.
fn extra_lines(gap: &str, line_break: &str) -> String {
    gap.lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty() && *line != "+" && *line != EMPTY)
        .map(|line| format!("{line_break}{line}"))
        .collect()
}

/// Turns what the writer returns into something that fits into the source.
fn finish(text: String, source: &str) -> String {
    let text = text.trim_end_matches('\n').to_string();
    with_line_breaks(text, line_break(source))
}

/// Writes everything from the first delimiter of a block to the last one.
fn splice_delimited(
    source: &str,
    opening: &Range<usize>,
    closing: &Range<usize>,
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
    syntax: &AsciidocSyntax,
) -> io::Result<String> {
    let start = source[opening.end..]
        .find('\n')
        .map_or(closing.start, |at| opening.end + at + 1);
    let container = Container {
        source,
        range: start..closing.start,
        blocks,
        paragraphs: old,
        prefix: String::new(),
        kind: ContainerKind::Quote,
    };
    let mut content = splice_blocks(&container, new, syntax)?;
    if !content.is_empty() && !content.ends_with('\n') && !closing.is_empty() {
        content.push_str(line_break(source));
    }
    Ok(format!(
        "{}{content}{}",
        &source[opening.start..start],
        &source[closing.clone()]
    ))
}

/// Replaces the text of a quote or an admonition without any delimiters.
fn splice_quoted_text(
    source: &str,
    block: &SourceBlock,
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
) -> Option<String> {
    static ADMONITION: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?:NOTE|TIP|IMPORTANT|WARNING|CAUTION)(?::\s+$|\b.*\])").unwrap()
    });
    let [text] = blocks else {
        return None;
    };
    let (
        [Paragraph::Text { content: old_text }, old_rest @ ..],
        [new_text @ Paragraph::Text { content }, new_rest @ ..],
    ) = (old, new)
    else {
        return None;
    };
    if old_rest != new_rest || is_empty(new_text) || text.content.is_empty() {
        return None;
    }
    let before = &source[block.range.start..text.content.start];
    let mut content = content.clone();
    if ADMONITION.is_match(before) {
        if content.first() != old_text.first() {
            return None;
        }
        content.remove(0);
        if let Some(first) = content.first_mut() {
            if first.style == InlineStyle::None {
                first.text = first.text.trim_start().to_string();
            }
        }
    }
    let text_source = with_line_breaks(render_attached_text(&content), line_break(source));
    Some(format!(
        "{before}{text_source}{}",
        &source[text.content.end..block.range.end]
    ))
}

fn splice_table(
    source: &str,
    range: &Range<usize>,
    rows: &[SourceRow],
    old: &[TableRow],
    new: &[TableRow],
) -> io::Result<Option<String>> {
    let columns = old.first().map_or(0, |row| row.cells.len());
    if rows.len() != old.len() || new.is_empty() || new.iter().any(|row| row.cells.len() != columns)
    {
        return Ok(None);
    }
    let score = |old: &TableRow, new: &TableRow| {
        let cells = old.cells.iter().zip(&new.cells);
        let shared = cells.filter(|(old, new)| old == new).count();
        1 + (shared * 100 / columns.max(1)) as u32
    };
    let units: Vec<_> = (0..rows.len()).map(|index| index..index + 1).collect();
    let ops = plan(&units, old, new, &score);

    // If there are as many rows as before, only the cells have changed.
    let is_same_shape = ops.iter().enumerate().all(|(idx, op)| {
        matches!(op, Op::Keep(row) if *row == idx)
            || matches!(op, Op::Replace(row, new) if *row == idx && *new == idx)
    });
    if is_same_shape {
        let mut output = String::new();
        let mut position = range.start;
        for ((row, old), new) in rows.iter().zip(old).zip(new) {
            let Some(edits) = edit_cells(source, row, old, new) else {
                return Ok(None);
            };
            for (cell, text) in edits {
                output.push_str(&source[position..cell.start]);
                output.push_str(&text);
                position = cell.end;
            }
        }
        output.push_str(&source[position..range.end]);
        return Ok(Some(output));
    }

    let ranges: Vec<_> = rows.iter().filter_map(|row| row.range.clone()).collect();
    if ranges.len() != rows.len() {
        return Ok(None);
    }
    // Rows with a cell in common have to stay together.
    let mut previous = None;
    for op in &ops {
        let row = match op {
            Op::Keep(row) | Op::Replace(row, _) => Some(*row),
            Op::Delete(_) | Op::Move(_) | Op::Insert(_) => None,
        };
        let is_apart = match op {
            Op::Keep(row) | Op::Replace(row, _) => {
                rows[*row].is_attached && previous != row.checked_sub(1)
            }
            Op::Delete(row) | Op::Move(row) => rows[*row].is_attached,
            Op::Insert(_) => false,
        };
        if is_apart {
            return Ok(None);
        }
        previous = row;
    }

    // Whether there is a header can depend on the first row.
    let keeps_first = matches!(ops.first(), Some(Op::Keep(0) | Op::Replace(0, 0)));
    let new_first_rows = usize::from(old[0].cells.iter().all(|cell| cell.is_header));
    let head = &source[range.start..ranges[0].start];
    if !keeps_first && (new_first_rows > 0 || !head.contains("%noheader")) {
        return Ok(None);
    }

    if new_first_rows > 0 && new.len() == 1 && !head.contains("header") {
        // Something has to follow for the first row to be a header.
        return Ok(None);
    }

    let mut models = rows.iter().zip(old).skip(new_first_rows);
    let Some((model, model_row)) = models.find(|(row, _)| row.cells.len() == columns) else {
        return Ok(None);
    };
    let model_range = model.range.clone().unwrap_or_default();
    let is_single_line = !source[model_range].contains('\n');
    let render = |row: &TableRow| {
        let separator = if is_single_line { " " } else { "\n" };
        let models = model.cells.iter().zip(&model_row.cells);
        let cells = row.cells.iter().zip(models);
        let cells: Vec<_> = cells
            .map(|(cell, (source_cell, model))| render_new_cell(source, cell, source_cell, model))
            .collect();
        finish(cells.join(separator), source)
    };
    let is_editable = ops.iter().all(|op| match op {
        // A row can only be written anew if all of its cells are its own.
        Op::Replace(row, new_row) => {
            rows[*row].cells.len() == columns
                || edit_cells(source, &rows[*row], &old[*row], &new[*new_row]).is_some()
        }
        _ => true,
    });
    if !is_editable {
        return Ok(None);
    }
    let mut write = |op: &Op, _| match *op {
        Op::Keep(row) | Op::Move(row) | Op::Delete(row) => {
            Ok(source[ranges[row].clone()].to_string())
        }
        Op::Replace(row, new_row) => {
            let new = &new[new_row];
            let Some(edits) = edit_cells(source, &rows[row], &old[row], new) else {
                return Ok(render(new));
            };
            let mut output = String::new();
            let mut position = ranges[row].start;
            for (cell, text) in edits {
                output.push_str(&source[position..cell.start]);
                output.push_str(&text);
                position = cell.end;
            }
            output.push_str(&source[position..ranges[row].end]);
            Ok(output)
        }
        Op::Insert(new_row) => Ok(render(&new[new_row])),
    };
    let last_gap = match ranges.as_slice() {
        [.., before, last] => &source[before.end..last.start],
        _ => line_break(source),
    };
    let gap = if last_gap.trim().is_empty() {
        last_gap
    } else {
        line_break(source)
    };
    if new_first_rows == 0 {
        return join_items(source, range, &ranges, gap, ops, &mut write).map(Some);
    }

    // The blank line below the first row can be what makes it a header.
    let Some(second) = ranges.get(1) else {
        return Ok(None);
    };
    let header = write(&ops[0], 0)?;
    let others = ops[1..].iter().map(|op| match *op {
        Op::Keep(row) => Op::Keep(row - 1),
        Op::Replace(row, new_row) => Op::Replace(row - 1, new_row),
        Op::Delete(row) => Op::Delete(row - 1),
        Op::Move(row) => Op::Move(row - 1),
        Op::Insert(new_row) => Op::Insert(new_row),
    });
    let mut write_other = |op: &Op, index: usize| match *op {
        Op::Keep(row) => write(&Op::Keep(row + 1), index),
        Op::Replace(row, new_row) => write(&Op::Replace(row + 1, new_row), index),
        Op::Delete(row) => write(&Op::Delete(row + 1), index),
        Op::Move(row) => write(&Op::Move(row + 1), index),
        Op::Insert(new_row) => write(&Op::Insert(new_row), index),
    };
    let rest = join_items(
        source,
        &(second.start..range.end),
        &ranges[1..],
        gap,
        others.collect(),
        &mut write_other,
    )?;
    Ok(Some(format!(
        "{}{header}{}{rest}",
        &source[range.start..ranges[0].start],
        &source[ranges[0].end..second.start]
    )))
}

/// Returns the cells of a row that have changed, along with their new text.
fn edit_cells(
    source: &str,
    row: &SourceRow,
    old: &TableRow,
    new: &TableRow,
) -> Option<Vec<(Range<usize>, String)>> {
    let mut edits = Vec::new();
    for (column, (old, new)) in old.cells.iter().zip(&new.cells).enumerate() {
        if old == new {
            continue;
        }
        let cell = row.cells.iter().find(|cell| cell.column == column)?;
        if old.is_header != new.is_header {
            return None;
        }
        let content = without_style(&new.content, cell.style);
        let mut range = cell.range.clone();
        let mut text = render_cell(content.as_ref().unwrap_or(&new.content));
        if content.is_none() {
            // The style of the column can be overridden, unless that's been done.
            let before = source[..range.start].trim_end_matches([' ', '\t']);
            let before = before.strip_suffix('|')?;
            if !before.ends_with(char::is_whitespace) {
                return None;
            }
            range.start = before.len();
            text = format!("d|{text}");
        }
        text = with_line_breaks(text, line_break(source));
        if source[cell.range.end..].starts_with('|') {
            // The end of the text could be read as the format of the next cell.
            text.push(' ');
        }
        edits.push((range, text));
    }
    Some(edits)
}

/// Writes a new cell into the same column as `model`.
fn render_new_cell(
    source: &str,
    cell: &TableCell,
    source_cell: &SourceCell,
    model: &TableCell,
) -> String {
    // If the model has a format of its own, it says nothing about the column.
    let line = line_around(source, source_cell.range.start);
    let before = &source[line.start..source_cell.range.start];
    let before = before.trim_end().trim_end_matches('|');
    let has_format = before.ends_with(|ch: char| ch.is_ascii_alphabetic());
    let content = without_style(&cell.content, source_cell.style);
    let (format, content) = match content {
        Some(content) if !has_format && cell.is_header == model.is_header => ("", content),
        _ if cell.is_header => ("h", cell.content.clone()),
        _ => ("d", cell.content.clone()),
    };
    format!("{format}|{}", render_cell(&content))
}

/// Removes the style that all of the cells in a column have.
fn without_style(content: &[Span], style: InlineStyle) -> Option<Vec<Span>> {
    if style == InlineStyle::None || content.is_empty() {
        return Some(content.to_vec());
    }
    let [span] = content else {
        return None;
    };
    if span.style != style {
        return None;
    }
    let mut content = span.children.clone();
    if !span.text.is_empty() {
        content.insert(0, Span::new_text(&span.text));
    }
    Some(content)
}
