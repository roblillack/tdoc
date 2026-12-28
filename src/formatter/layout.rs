//! Breaks documents into lines, without losing track of what each piece of text is.

use super::styled::{Decoration, StyledLine, StyledSpan, StyledText};
use super::{FormattingStyle, LinkIndexFormat};
use crate::footnotes::{self, Footnotes};
use crate::metadata::Metadata;
use crate::{
    AlertKind, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, ParagraphType,
    Span, TableRow,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SUPERSCRIPTS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];

/// A visible stand-in for a character that has no printable form, or `None` if
/// the character should be written as-is.
///
/// `\n` and `\t` are left alone: both are real layout whitespace that the
/// formatter positions itself.
fn control_picture(ch: char) -> Option<char> {
    match ch {
        '\n' | '\t' => None,
        // Unicode Control Pictures: U+2400 + code point, i.e. ␀..␟ (ESC -> ␛).
        '\u{0}'..='\u{1f}' => char::from_u32(0x2400 + ch as u32),
        '\u{7f}' => Some('\u{2421}'), // ␡
        // The C1 controls have no picture of their own; flag them generically.
        '\u{80}'..='\u{9f}' => Some('\u{fffd}'), // <?>
        _ => None,
    }
}

/// Substitutes the [`control_picture`] of a non-printable character that came out
/// of the *document*, so it can never act on the terminal.
///
/// A terminal reads control characters as commands. Text carrying its own escape
/// sequence would therefore be executed rather than shown — a note containing
/// `\x1b[31m` would recolor the rest of the page — and even a lone `ESC` corrupts
/// the layout. Substituting keeps the character visible, one cell wide, and inert.
///
/// Everything that comes from the document has to pass through here.
pub(super) fn printable(ch: char) -> char {
    control_picture(ch).unwrap_or(ch)
}

/// The columns that a character of a code block takes up. Tabs count as one.
fn code_char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(1)
}

/// What a line consists of. Only characters take up any space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Char(char),
    /// An escape sequence from one of the prefixes in the [`FormattingStyle`].
    Escape(Rc<str>),
    Begin(Mark),
    End(Mark),
}

/// What sets the text between a [`Item::Begin`] and an [`Item::End`] apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Style(InlineStyle),
    /// The index of the link among all [`Lines::links`].
    Link(usize),
    CodeBlock,
    /// See [`Decoration::Line`].
    Line,
    /// See [`Decoration::Rule`].
    Rule,
    /// The index of the kind in [`AlertKind::ALL`], if it is in there.
    Alert(Option<usize>),
}

pub(super) type Text = Vec<Item>;

impl Item {
    fn is_whitespace(&self) -> bool {
        matches!(self, Item::Char(ch) if ch.is_whitespace())
    }

    fn is_line_break(&self) -> bool {
        *self == Item::Char('\n')
    }
}

/// Text that is not from the document.
fn plain(text: &str) -> Text {
    text.chars().map(Item::Char).collect()
}

fn spaces(count: usize) -> Text {
    vec![Item::Char(' '); count]
}

fn marked(mark: Mark, text: Text) -> Text {
    if text.is_empty() {
        return text;
    }
    let mut items = Vec::with_capacity(text.len() + 2);
    items.push(Item::Begin(mark));
    items.extend(text);
    items.push(Item::End(mark));
    items
}

/// One of the prefixes in the [`FormattingStyle`], which may have escape sequences.
fn prefix_items(prefix: &str) -> Text {
    let mut items = Vec::new();
    let mut rest = prefix;
    while let Some(ch) = rest.chars().next() {
        let length = escape_length(rest);
        if length > 0 {
            items.push(Item::Escape(rest[..length].into()));
            rest = &rest[length..];
        } else {
            items.push(Item::Char(ch));
            rest = &rest[ch.len_utf8()..];
        }
    }
    items
}

/// How long the escape sequence at the start of `text` is: a color, or the start or the
/// end of a hyperlink. 0 if there is none.
fn escape_length(text: &str) -> usize {
    if let Some(parameters) = text.strip_prefix("\x1b[") {
        let end = parameters.find(|ch: char| !(ch.is_ascii_digit() || ch == ';'));
        return match end {
            Some(end) if parameters[end..].starts_with('m') => end + 3,
            _ => 0,
        };
    }
    if text.starts_with("\x1b]8;") {
        return text.find("\x1b\\").map_or(0, |end| end + 2);
    }
    0
}

fn visible_width(text: &[Item]) -> usize {
    let chars = text.iter().filter_map(|item| match item {
        Item::Char(ch) => Some(*ch),
        _ => None,
    });
    if chars.clone().all(|ch| matches!(ch, ' '..='~')) {
        return chars.count();
    }
    // Several characters can be shown as one.
    UnicodeWidthStr::width(chars.collect::<String>().as_str())
}

fn trim_end(text: &[Item]) -> &[Item] {
    let end = text.iter().rposition(|item| !item.is_whitespace());
    &text[..end.map_or(0, |last| last + 1)]
}

fn trim(text: &[Item]) -> &[Item] {
    let text = trim_end(text);
    let start = text.iter().position(|item| !item.is_whitespace());
    &text[start.unwrap_or(0)..]
}

fn without_line_breaks(mut text: Text) -> Text {
    for item in &mut text {
        if item.is_line_break() {
            *item = Item::Char(' ');
        }
    }
    text
}

/// The number of spaces at the start of a line, and the rest of it. Non-breaking ones count
/// as well: they are how HTML indents a line.
fn split_indentation(text: &[Item]) -> (usize, &[Item]) {
    let is_space = |item: &Item| matches!(item, Item::Char(' ' | '\u{a0}'));
    let count = text.iter().take_while(|item| is_space(item)).count();
    (count, &text[count..])
}

/// The words and the whitespace of `text`, and whether each of them is the latter.
fn tokens(text: &[Item]) -> impl Iterator<Item = (bool, &[Item])> {
    text.chunk_by(|a, b| a.is_whitespace() == b.is_whitespace())
        .map(|token| (token[0].is_whitespace(), token))
}

/// Returns the visible width of the widest whitespace-delimited word in `text`.
fn longest_word_width(text: &[Item]) -> usize {
    tokens(text)
        .filter(|(is_whitespace, _)| !is_whitespace)
        .map(|(_, token)| visible_width(token))
        .max()
        .unwrap_or(0)
}

/// Splits `text` so the head occupies at most `max` visible columns, unless its first
/// character is wider than that.
fn split_at_visible_width(text: &[Item], max: usize) -> (&[Item], &[Item]) {
    let mut visible = 0usize;
    for (idx, item) in text.iter().enumerate() {
        let Item::Char(ch) = item else {
            continue;
        };
        let char_width = UnicodeWidthChar::width(*ch).unwrap_or(0);
        if visible + char_width > max && visible > 0 {
            return text.split_at(idx);
        }
        visible += char_width;
        if visible >= max {
            return text.split_at(idx + 1);
        }
    }
    (text, &[])
}

/// Replaces tabs with spaces up to the next multiple of 8 columns.
fn expand_tabs(line: &[Item]) -> Text {
    const TAB_WIDTH: usize = 8;
    let mut expanded = Vec::with_capacity(line.len());
    let mut column = 0;
    for item in line {
        match item {
            Item::Char('\t') => {
                let width = TAB_WIDTH - column % TAB_WIDTH;
                expanded.extend(spaces(width));
                column += width;
            }
            item => {
                if let Item::Char(ch) = item {
                    column += code_char_width(*ch);
                }
                expanded.push(item.clone());
            }
        }
    }
    expanded
}

/// The marks that have begun, but not ended yet.
#[derive(Debug, Default)]
struct Active {
    styles: Vec<InlineStyle>,
    links: Vec<usize>,
}

impl Active {
    fn follow(&mut self, text: &[Item], style: &FormattingStyle) {
        for item in text {
            match item {
                Item::Begin(Mark::Style(begun)) => self.styles.push(*begun),
                // Different styles can end the same way, such as those with a color.
                Item::End(Mark::Style(ended)) => {
                    self.styles.retain(|other| !style.ends_with(*other, *ended));
                }
                Item::Begin(Mark::Link(link)) => self.links.push(*link),
                Item::End(Mark::Link(_)) => {
                    self.links.pop();
                }
                _ => {}
            }
        }
    }

    /// Ends all of them at the end of a line, so that each line stands on its own.
    fn close(&self) -> impl Iterator<Item = Item> + '_ {
        let styles = self.styles.iter().rev().map(|style| Mark::Style(*style));
        let links = self.links.iter().rev().map(|link| Mark::Link(*link));
        styles.chain(links).map(Item::End)
    }

    /// Begins them again on the next line.
    fn open(&self) -> impl Iterator<Item = Item> + '_ {
        let links = self.links.iter().map(|link| Mark::Link(*link));
        let styles = self.styles.iter().map(|style| Mark::Style(*style));
        links.chain(styles).map(Item::Begin)
    }
}

impl FormattingStyle {
    /// Whether `style` is over once `ended` is.
    fn ends_with(&self, style: InlineStyle, ended: InlineStyle) -> bool {
        let end = |style| self.text_styles.get(&style).map(|tags| &tags.end);
        style == ended || (end(style).is_some() && end(style) == end(ended))
    }
}

/// What a number in the text stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Reference {
    /// The target of a link.
    Link(String),
    /// The key of a footnote.
    Footnote(String),
}

/// The link targets and footnotes that are listed at the end of a section.
#[derive(Debug, Default)]
struct References {
    /// Those of the current section. The first one has the number 1.
    pending: Vec<Reference>,
    indices: HashMap<Reference, usize>,
    /// The keys of all footnotes that have been referred to so far.
    seen_footnotes: HashSet<String>,
    /// Whether the list is being written right now.
    is_flushing: bool,
}

impl References {
    /// The number of a reference. The same one is only listed once in each section.
    fn index_of(&mut self, reference: Reference) -> usize {
        if let Some(&index) = self.indices.get(&reference) {
            return index;
        }
        if let Reference::Footnote(key) = &reference {
            self.seen_footnotes.insert(key.clone());
        }
        self.pending.push(reference.clone());
        let index = self.pending.len();
        self.indices.insert(reference, index);
        index
    }
}

/// A document that has been broken into lines.
pub(super) struct Lines {
    pub(super) lines: Vec<Text>,
    /// The targets of all links, in the order in which they are shown.
    pub(super) links: Vec<String>,
}

impl Lines {
    /// With only the marks that have escape sequences in `style`.
    pub(super) fn for_terminal(document: &Document, style: &FormattingStyle) -> Self {
        Layout::run(document, style, false)
    }

    /// With all marks.
    pub(super) fn with_all_marks(document: &Document, style: &FormattingStyle) -> Self {
        Layout::run(document, style, true)
    }

    pub(super) fn into_styled(self, style: &FormattingStyle) -> StyledText {
        StyledText {
            lines: self
                .lines
                .iter()
                .map(|line| styled_line(line, style))
                .collect(),
            links: self.links,
        }
    }
}

fn styled_line(line: &[Item], style: &FormattingStyle) -> StyledLine {
    let mut spans: Vec<StyledSpan> = Vec::new();
    let mut active = Active::default();
    let mut is_code_block = false;
    let mut decoration = None;
    // Whether the next character may look different from the last one.
    let mut is_new = true;
    for item in line {
        let mark = match item {
            Item::Char(ch) => {
                if is_new {
                    let styles = active.styles.iter().copied();
                    let next = StyledSpan {
                        text: String::new(),
                        styles: styles.filter(|it| *it != InlineStyle::None).collect(),
                        link: active.links.last().copied(),
                        is_code_block,
                        decoration: decoration.clone(),
                    };
                    let is_same = spans.last().is_some_and(|last| last.looks_like(&next));
                    if !is_same {
                        spans.push(next);
                    }
                    is_new = false;
                }
                if let Some(span) = spans.last_mut() {
                    span.text.push(*ch);
                }
                continue;
            }
            Item::Escape(_) => continue,
            Item::Begin(mark) | Item::End(mark) => mark,
        };
        is_new = true;
        let has_begun = matches!(item, Item::Begin(_));
        match mark {
            Mark::Style(_) | Mark::Link(_) => active.follow(std::slice::from_ref(item), style),
            Mark::CodeBlock => is_code_block = has_begun,
            Mark::Line => decoration = has_begun.then_some(Decoration::Line),
            Mark::Rule => decoration = has_begun.then_some(Decoration::Rule),
            Mark::Alert(index) => {
                let kind = index.map(|index| AlertKind::ALL[index].clone());
                decoration = has_begun.then_some(Decoration::Alert(kind));
            }
        }
    }
    StyledLine { spans }
}

struct Layout<'a> {
    style: &'a FormattingStyle,
    /// How wide lines can get. This is less than the style says within an alert.
    width: usize,
    has_all_marks: bool,
    lines: Vec<Text>,
    /// The one that is being written.
    line: Text,
    links: Vec<String>,
    references: References,
    footnotes: Footnotes,
    /// The styles around the span that is being formatted.
    open_styles: Vec<InlineStyle>,
    metadata: Option<&'a Metadata>,
}

impl<'a> Layout<'a> {
    fn run(document: &'a Document, style: &'a FormattingStyle, has_all_marks: bool) -> Lines {
        let mut paragraphs = Cow::Borrowed(document.paragraphs.as_slice());
        let footnotes = if footnotes::has_footnotes(&paragraphs) {
            Footnotes::take_from(paragraphs.to_mut())
        } else {
            Footnotes::default()
        };
        let mut layout = Layout {
            style,
            width: style.wrap_width,
            has_all_marks,
            lines: Vec::new(),
            line: Vec::new(),
            links: Vec::new(),
            references: References::default(),
            footnotes,
            open_styles: Vec::new(),
            metadata: document.metadata.as_ref(),
        };
        let indent = spaces(style.left_padding);
        layout.write_paragraphs(&paragraphs, &indent, &indent, &indent);
        layout.add_unused_footnotes();
        layout.flush_references(&indent);
        Lines {
            lines: layout.lines,
            links: layout.links,
        }
    }

    /// Whether the mark makes any difference. One that doesn't must not be in the text,
    /// as whitespace next to it is treated differently.
    fn has_mark(&self, mark: Mark) -> bool {
        match mark {
            Mark::Style(InlineStyle::None) => false,
            _ if self.has_all_marks => true,
            Mark::Style(style) => {
                let tags = self.style.text_styles.get(&style);
                tags.is_some_and(|tags| !tags.begin.is_empty() || !tags.end.is_empty())
            }
            Mark::Link(_) => self.style.enable_osc8_hyperlinks,
            _ => true,
        }
    }

    fn write(&mut self, text: &[Item]) {
        self.line.extend_from_slice(text);
    }

    fn end_line(&mut self) {
        self.lines.push(std::mem::take(&mut self.line));
    }

    fn write_line(&mut self, text: &[Item]) {
        self.write(text);
        self.end_line();
    }

    fn write_paragraphs(
        &mut self,
        paragraphs: &[Paragraph],
        first_prefix: &[Item],
        continuation_prefix: &[Item],
        blank_line_prefix: &[Item],
    ) {
        let mut previous_type: Option<ParagraphType> = None;

        for paragraph in paragraphs {
            let paragraph_type = paragraph.paragraph_type();
            let flushed_links = if matches!(
                paragraph_type,
                ParagraphType::Header1
                    | ParagraphType::Header2
                    | ParagraphType::Header3
                    | ParagraphType::Header4
                    | ParagraphType::Header5
                    | ParagraphType::Header6
            ) {
                self.flush_references(blank_line_prefix)
            } else {
                false
            };
            let previous_after = previous_type.map_or(0, blank_lines_after);
            let mut blank_lines = blank_lines_before(previous_type, paragraph_type);
            if flushed_links && blank_lines > 0 {
                blank_lines -= 1;
            }
            self.write_blank_lines(blank_line_prefix, previous_after.max(blank_lines));
            // Only the first line may contain the marker of a list item.
            let prefix = match previous_type {
                None => first_prefix,
                Some(_) => continuation_prefix,
            };
            self.write_paragraph(paragraph, prefix, continuation_prefix, blank_line_prefix);
            previous_type = Some(paragraph_type);
        }

        if let Some(last_type) = previous_type {
            self.write_blank_lines(blank_line_prefix, blank_lines_after(last_type));
        }
    }

    /// Writes the list of link targets and footnotes that the text since the last one
    /// refers to.
    fn flush_references(&mut self, prefix: &[Item]) -> bool {
        // A footnote can have headings, too.
        if self.references.is_flushing || self.references.pending.is_empty() {
            return false;
        }

        // What the footnotes refer to is in the same list.
        self.add_nested_references();
        self.references.is_flushing = true;
        let references = self.references.pending.clone();

        self.write_blank_lines(prefix, 1);
        let label_width = self.format_link_index(references.len()).chars().count();
        for (idx, reference) in references.iter().enumerate() {
            let number = self.format_link_index(idx + 1);
            let label = format!("{number:>label_width$} ");
            let first_prefix = [prefix, &plain(&label)].concat();
            let continuation_prefix = [prefix, &spaces(label.chars().count())].concat();
            match reference {
                Reference::Link(target) => {
                    let mut text = Vec::new();
                    self.format_link(target, &mut text, |_, text| push_text(text, target));
                    self.write_wrapped_text(&text, &first_prefix, &continuation_prefix);
                    self.end_line();
                }
                Reference::Footnote(key) => {
                    let children = self.footnotes.get(key).unwrap_or_default().to_vec();
                    if children.is_empty() {
                        self.write_line(trim_end(&first_prefix));
                    }
                    self.write_paragraphs(
                        &children,
                        &first_prefix,
                        &continuation_prefix,
                        &continuation_prefix,
                    );
                }
            }
        }

        self.references.pending.clear();
        self.references.indices.clear();
        self.references.is_flushing = false;
        true
    }

    /// Gives a number to everything that the pending footnotes refer to.
    fn add_nested_references(&mut self) {
        let mut idx = 0;
        while let Some(reference) = self.references.pending.get(idx) {
            if let Reference::Footnote(key) = reference {
                let mut children = self.footnotes.get(key).unwrap_or_default().to_vec();
                footnotes::visit_spans_mut(&mut children, &mut |span| {
                    self.reference_index(span);
                });
            }
            idx += 1;
        }
    }

    /// Adds the footnotes that nothing refers to, so that nothing is missing.
    fn add_unused_footnotes(&mut self) {
        self.add_nested_references();
        for key in self.footnotes.keys().to_vec() {
            if !self.references.seen_footnotes.contains(&key) {
                self.references.index_of(Reference::Footnote(key));
                self.add_nested_references();
            }
        }
    }

    fn write_paragraph(
        &mut self,
        paragraph: &Paragraph,
        prefix: &[Item],
        continuation_prefix: &[Item],
        blank_line_prefix: &[Item],
    ) {
        match paragraph.paragraph_type() {
            ParagraphType::Header1 => self.write_header1(paragraph.content(), prefix),
            ParagraphType::Header2 => {
                let underline = self.style.heading_underlines[0];
                self.write_underlined_header(paragraph.content(), underline, prefix);
            }
            ParagraphType::Header3 => {
                let underline = self.style.heading_underlines[1];
                self.write_underlined_header(paragraph.content(), underline, prefix);
            }
            ParagraphType::Header4 | ParagraphType::Header5 | ParagraphType::Header6 => {
                // These are only bold.
                let text = self.heading_text(paragraph.content());
                self.write_wrapped_text(&text, prefix, prefix);
                self.end_line();
            }
            ParagraphType::Text => {
                self.write_text(paragraph.content(), prefix, continuation_prefix);
            }
            ParagraphType::CodeBlock => self.write_code_block(
                paragraph.content(),
                paragraph.language(),
                prefix,
                continuation_prefix,
            ),
            ParagraphType::Alert => self.write_alert(paragraph, prefix, continuation_prefix),
            ParagraphType::Quote => {
                let quote_prefix = marked(Mark::Line, prefix_items(&self.style.quote_prefix));
                let first_prefix = [prefix, &quote_prefix].concat();
                let quote_continuation = [continuation_prefix, &quote_prefix].concat();
                self.write_paragraphs(
                    paragraph.children(),
                    &first_prefix,
                    &quote_continuation,
                    &quote_continuation,
                );
            }
            ParagraphType::UnorderedList => {
                let bullet = prefix_items(&self.style.unordered_list_item_prefix);
                self.write_list(
                    paragraph.entries(),
                    |_| bullet.clone(),
                    prefix,
                    continuation_prefix,
                    blank_line_prefix,
                );
            }
            ParagraphType::OrderedList => self.write_list(
                paragraph.entries(),
                |idx| plain(&format!("{:2}. ", idx + 1)),
                prefix,
                continuation_prefix,
                blank_line_prefix,
            ),
            ParagraphType::Checklist => {
                self.write_checklist(paragraph.checklist_items(), prefix, continuation_prefix);
            }
            ParagraphType::Table => {
                self.write_table(paragraph.rows(), prefix, continuation_prefix);
            }
            ParagraphType::HorizontalRule => self.write_horizontal_rule(prefix),
            // These have been taken out of the document.
            ParagraphType::Footnote => {}
            ParagraphType::DefinitionList => self.write_definition_list(
                paragraph.definition_items(),
                prefix,
                continuation_prefix,
                blank_line_prefix,
            ),
        }
    }

    fn write_list(
        &mut self,
        entries: &[Vec<Paragraph>],
        marker: impl Fn(usize) -> Text,
        prefix: &[Item],
        continuation_prefix: &[Item],
        blank_line_prefix: &[Item],
    ) {
        for (idx, entry) in entries.iter().enumerate() {
            if idx > 0 {
                self.write_blank_lines(blank_line_prefix, 1);
            }
            // The first line may contain the marker of an outer list item.
            let outer = if idx == 0 {
                prefix
            } else {
                continuation_prefix
            };
            let first_prefix = [outer, &marker(idx)].concat();
            let width = visible_width(&first_prefix);
            let missing = width.saturating_sub(visible_width(continuation_prefix));
            let entry_continuation = [continuation_prefix, &spaces(missing)].concat();
            self.write_paragraphs(
                entry,
                &first_prefix,
                &entry_continuation,
                &entry_continuation,
            );
        }
    }

    /// Renders an alert, which has a colored bar on its left, or else a line on each side.
    fn write_alert(
        &mut self,
        paragraph: &Paragraph,
        prefix: &[Item],
        continuation_prefix: &[Item],
    ) {
        let prefix_width = visible_width(prefix).max(visible_width(continuation_prefix));
        let alert_prefix = self.style.alert_prefixes.as_ref().map(|prefixes| {
            let mut kinds = AlertKind::ALL.iter();
            let index = kinds.position(|kind| Some(kind) == paragraph.alert());
            let prefix = index.map_or(&self.style.other_alert_prefix, |index| &prefixes[index]);
            marked(Mark::Alert(index), prefix_items(prefix))
        });
        let borders_width = alert_prefix.as_deref().map_or("|  |".len(), visible_width);
        let width = self.width.saturating_sub(prefix_width + borders_width);
        let width = width.max(1);

        // The lines have to be complete before anything can be put on their right.
        let outer_width = std::mem::replace(&mut self.width, width);
        let outer_lines = std::mem::take(&mut self.lines);
        let children = paragraph.children_with_alert_title(self.metadata);
        self.write_paragraphs(&children, &[], &[], &[]);
        self.width = outer_width;
        let lines = std::mem::replace(&mut self.lines, outer_lines);

        let is_filled = |line: &Text| !line.is_empty();
        let first = lines.iter().position(is_filled).unwrap_or(0);
        let count = lines
            .iter()
            .rposition(is_filled)
            .map_or(1, |last| last + 1 - first);
        let empty = Vec::new();
        let lines = lines.iter().skip(first).chain([&empty]).take(count);
        for (idx, line) in lines.enumerate() {
            self.write(if idx == 0 {
                prefix
            } else {
                continuation_prefix
            });
            if let Some(alert_prefix) = &alert_prefix {
                self.write(alert_prefix);
                self.write(line);
            } else {
                self.write(&plain("| "));
                self.write(line);
                self.write(&spaces(width.saturating_sub(visible_width(line))));
                self.write(&plain(" |"));
            }
            self.end_line();
        }
    }

    /// Renders a definition list: each term sits at the left margin (emphasized
    /// in bold) with its definition indented beneath it, and a blank line separates
    /// groups.
    fn write_definition_list(
        &mut self,
        items: &[DefinitionItem],
        prefix: &[Item],
        continuation_prefix: &[Item],
        blank_line_prefix: &[Item],
    ) {
        let definition_indent = [continuation_prefix, &spaces(4)].concat();

        for (item_idx, item) in items.iter().enumerate() {
            if item_idx > 0 {
                self.write_blank_lines(blank_line_prefix, 1);
            }

            for (term_idx, term) in item.terms.iter().enumerate() {
                let term_prefix = if item_idx == 0 && term_idx == 0 {
                    prefix
                } else {
                    continuation_prefix
                };
                let bold_term =
                    vec![Span::new_styled(InlineStyle::Bold).with_children(term.clone())];
                self.write_text(&bold_term, term_prefix, continuation_prefix);
            }

            // Render the whole definition as one block so its paragraphs are
            // separated by the usual blank line (the first sits directly under
            // the term, with no blank line between term and definition).
            self.write_paragraphs(
                &item.definition,
                &definition_indent,
                &definition_indent,
                &definition_indent,
            );
        }
    }

    /// Renders a horizontal rule: a dim, centered run of Unicode line
    /// characters split by a spaced bullet (`───── • ─────`).
    fn write_horizontal_rule(&mut self, prefix: &[Item]) {
        // Ten line characters (five per side) around a spaced, centered bullet.
        const HALF: &str = "─────";
        let rule = plain(&format!("{HALF} • {HALF}"));

        let available_width = self.width.saturating_sub(visible_width(prefix));
        let padding = available_width.saturating_sub(visible_width(&rule)) / 2;
        self.write(prefix);
        self.write(&spaces(padding));
        self.write_line(&marked(Mark::Rule, rule));
    }

    fn write_table(&mut self, rows: &[TableRow], prefix: &[Item], continuation_prefix: &[Item]) {
        let column_count = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
        if column_count == 0 {
            return;
        }

        // Pre-render each cell. Newlines within cell content are flattened to
        // spaces; line breaks are re-introduced later by wrapping each cell to its
        // column width.
        let mut cell_text: Vec<Vec<(Text, bool)>> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut texts = Vec::with_capacity(column_count);
            for col in 0..column_count {
                texts.push(match row.cells.get(col) {
                    Some(cell) => {
                        let text = without_line_breaks(self.format_spans(&cell.content));
                        (text, cell.is_header)
                    }
                    None => (Vec::new(), false),
                });
            }
            cell_text.push(texts);
        }

        // Each column has a natural (preferred) width — the widest single-line
        // cell — and a minimum width — the widest unbreakable word. The
        // minimum keeps a column from shrinking so far that a word no longer
        // fits, unless even the minimums cannot fit the available width.
        let mut natural = vec![0usize; column_count];
        let mut minimum = vec![0usize; column_count];
        for row in &cell_text {
            for (col, (text, _)) in row.iter().enumerate() {
                natural[col] = natural[col].max(visible_width(text));
                minimum[col] = minimum[col].max(longest_word_width(text));
            }
        }

        // Work out how much horizontal space the table may occupy. Each column
        // contributes its content plus three structural characters (two
        // padding spaces and a trailing border); the table also has a single
        // leading border.
        let prefix_width = visible_width(prefix).max(visible_width(continuation_prefix));
        let structural = 3 * column_count + 1;
        let available = self.width.saturating_sub(prefix_width);
        let content_budget = available.saturating_sub(structural);

        let widths = allocate_table_widths(&natural, &minimum, content_budget);

        // Wrap every cell to its assigned column width up front so we know how
        // many physical lines each row needs.
        let mut wrapped: Vec<Vec<Vec<Text>>> = Vec::with_capacity(cell_text.len());
        for row in cell_text {
            let mut wrapped_row = Vec::with_capacity(column_count);
            for ((text, is_header), width) in row.into_iter().zip(&widths) {
                let text = if is_header { self.bold(text) } else { text };
                wrapped_row.push(self.wrap_cell(&text, *width));
            }
            wrapped.push(wrapped_row);
        }

        // Build the three horizontal rules (top, between rows, bottom). They
        // share the same column segments and differ only in their corner and
        // junction glyphs: the box-drawing preset gives each rule its proper
        // corners, while the ASCII preset renders every junction as `+`.
        let borders = &self.style.table_borders;
        let rule = |left: char, join: char, right: char| {
            let mut rule = vec![Item::Char(left)];
            for (idx, width) in widths.iter().enumerate() {
                if idx > 0 {
                    rule.push(Item::Char(join));
                }
                rule.resize(rule.len() + width + 2, Item::Char(borders.horizontal));
            }
            rule.push(Item::Char(right));
            rule
        };
        let top_rule = rule(borders.top_left, borders.top_join, borders.top_right);
        let separator_rule = rule(borders.left_join, borders.cross, borders.right_join);
        let bottom_rule = rule(
            borders.bottom_left,
            borders.bottom_join,
            borders.bottom_right,
        );

        self.write(prefix);
        self.write_line(&top_rule);

        let last_row = wrapped.len().saturating_sub(1);
        for (row_idx, wrapped_row) in wrapped.iter().enumerate() {
            let row_height = wrapped_row.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for line_idx in 0..row_height {
                self.write(continuation_prefix);
                self.line.push(Item::Char(borders.vertical));
                for (cell_lines, width) in wrapped_row.iter().zip(&widths) {
                    let text = cell_lines.get(line_idx).map_or(&[][..], Vec::as_slice);
                    self.write(&spaces(1));
                    self.write(text);
                    self.write(&spaces(width.saturating_sub(visible_width(text)) + 1));
                    self.line.push(Item::Char(borders.vertical));
                }
                self.end_line();
            }
            self.write(continuation_prefix);
            self.write_line(if row_idx == last_row {
                &bottom_rule
            } else {
                &separator_rule
            });
        }
    }

    /// Word-wraps the text of a table cell to the given visible `width`. All marks end
    /// with each line and begin again on the next, so each line stands on its
    /// own — important because table cells are padded and bordered
    /// independently. Words wider than `width` are hard-broken.
    fn wrap_cell(&self, text: &[Item], width: usize) -> Vec<Text> {
        let width = width.max(1);
        let mut lines: Vec<Text> = Vec::new();
        let mut active = Active::default();

        let mut current = Vec::new();
        let mut current_width = 0usize;
        let mut pending_whitespace = 0usize;

        for (is_whitespace, token) in tokens(text) {
            if is_whitespace {
                pending_whitespace += token.len();
                continue;
            }

            let mut word = token;
            loop {
                let word_width = visible_width(word);
                let whitespace_width = if current_width == 0 {
                    0
                } else {
                    pending_whitespace
                };

                if current_width + whitespace_width + word_width <= width {
                    current.extend(spaces(whitespace_width));
                    current_width += whitespace_width + word_width;
                    pending_whitespace = 0;
                    current.extend_from_slice(word);
                    active.follow(word, self.style);
                    break;
                }

                // The word does not fit. If the line already has content, end
                // it and retry the word on a fresh line. Otherwise, the word is
                // still too wide: hard-break it so the column never overflows.
                if current_width == 0 {
                    let (head, tail) = split_at_visible_width(word, width);
                    active.follow(head, self.style);
                    current.extend_from_slice(head);
                    word = tail;
                }
                current.extend(active.close());
                lines.push(std::mem::take(&mut current));
                current.extend(active.open());
                current_width = 0;
                pending_whitespace = 0;
            }
        }

        if current_width > 0 || lines.is_empty() {
            lines.push(current);
        }

        lines
    }

    fn write_checklist(
        &mut self,
        items: &[ChecklistItem],
        prefix: &[Item],
        continuation_prefix: &[Item],
    ) {
        for (idx, item) in items.iter().enumerate() {
            let prefix = if idx == 0 {
                prefix
            } else {
                continuation_prefix
            };
            let marker = plain(if item.checked { "[✓] " } else { "[ ] " });
            let first_prefix = [prefix, &marker].concat();
            let continuation = [continuation_prefix, &spaces(marker.len())].concat();

            let text = self.format_spans(&item.content);
            self.write_wrapped_text(&text, &first_prefix, &continuation);
            self.end_line();
            self.write_checklist(&item.children, &continuation, &continuation);
        }
    }

    fn write_code_block(
        &mut self,
        spans: &[Span],
        language: Option<&str>,
        prefix: &[Item],
        continuation_prefix: &[Item],
    ) {
        let language = language.filter(|_| self.style.show_code_language);
        self.write_code_block_fence(language, prefix);

        let mut code = Vec::new();
        for span in spans {
            self.collect_code(span, &mut code);
        }
        if !code.is_empty() {
            let mut active = Active::default();
            for line in code.split(Item::is_line_break) {
                // Terminals don't fill the space that a tab skips.
                let line = if self.fills_code_blocks() {
                    expand_tabs(line)
                } else {
                    line.to_vec()
                };
                self.write_code_line(&line, &mut active, continuation_prefix);
            }
        }

        self.write_code_block_fence(None, continuation_prefix);
    }

    /// Whether code blocks have a style, which their whole width is to be shown in.
    fn fills_code_blocks(&self) -> bool {
        !self.style.code_block_style.begin.is_empty()
    }

    /// Writes a line of code, broken wherever the space ends.
    fn write_code_line(&mut self, line: &[Item], active: &mut Active, prefix: &[Item]) {
        let available_width = self.width.saturating_sub(visible_width(prefix)).max(1);
        let mut remaining = line;
        loop {
            let mut width = 0;
            let mut has_text = false;
            let end = remaining.iter().position(|item| {
                let Item::Char(ch) = item else {
                    return false;
                };
                width += code_char_width(*ch);
                // There is at least one character on each line.
                std::mem::replace(&mut has_text, true) && width > available_width
            });
            let (chunk, rest) = remaining.split_at(end.unwrap_or(remaining.len()));
            let mut row: Text = active.open().collect();
            row.extend_from_slice(chunk);
            active.follow(chunk, self.style);
            row.extend(active.close());
            self.write_code_block_row(row, prefix);
            remaining = rest;
            if remaining.is_empty() {
                return;
            }
        }
    }

    fn write_code_block_fence(&mut self, language: Option<&str>, prefix: &[Item]) {
        let width = self.code_block_width(prefix);
        let character = self.style.code_block_line;
        let mut line = Vec::new();
        if let Some(language) = language {
            let words: Vec<&str> = language.split_whitespace().collect();
            let title = format!("{character}{character} {} ", words.join(" "));
            let title: Text = title.chars().map(printable).map(Item::Char).collect();
            // There is always some of the line on the right.
            line.extend_from_slice(split_at_visible_width(&title, width - 1).0);
        }
        let rest = width.saturating_sub(visible_width(&line));
        line.resize(line.len() + rest, Item::Char(character));
        self.write_code_block_row(marked(Mark::Line, line), prefix);
    }

    fn code_block_width(&self, prefix: &[Item]) -> usize {
        const MIN_WIDTH: usize = 4;
        let available_width = self.width.saturating_sub(visible_width(prefix));
        available_width.max(MIN_WIDTH)
    }

    /// Writes a row of a code block, and fills it if code blocks have a style.
    fn write_code_block_row(&mut self, mut text: Text, prefix: &[Item]) {
        self.write(prefix);
        if self.fills_code_blocks() {
            let width = self.code_block_width(prefix);
            text.extend(spaces(width.saturating_sub(visible_width(&text))));
        }
        self.write_line(&marked(Mark::CodeBlock, text));
    }

    /// The text of a code block. All that is left of its formatting are the links.
    fn collect_code(&mut self, span: &Span, text: &mut Text) {
        let write = |layout: &mut Self, text: &mut Text| {
            push_text(text, &span.text);
            for child in &span.children {
                layout.collect_code(child, text);
            }
        };
        match &span.link_target {
            Some(target) if span.style == InlineStyle::Link && span.has_content() => {
                self.format_link(target, text, write);
            }
            _ => write(self, text),
        }
    }

    fn write_blank_lines(&mut self, prefix: &[Item], count: usize) {
        for _ in 0..count {
            self.write_line(prefix);
        }
    }

    fn heading_text(&mut self, spans: &[Span]) -> Text {
        let text = without_line_breaks(self.format_spans(spans));
        self.bold(trim(&text).to_vec())
    }

    fn write_header1(&mut self, spans: &[Span], prefix: &[Item]) {
        let text = self.heading_text(spans);
        let text_width = visible_width(&text);
        let available_width = self.width.saturating_sub(visible_width(prefix));
        if text_width <= available_width {
            self.write(prefix);
            self.write(&spaces((available_width - text_width) / 2));
            self.write(&text);
        } else {
            self.write_wrapped_text(&text, prefix, prefix);
        }
        self.end_line();
    }

    fn write_underlined_header(&mut self, spans: &[Span], underline: char, prefix: &[Item]) {
        let text = self.heading_text(spans);
        let first = self.lines.len();
        self.write_wrapped_text(&text, prefix, prefix);
        self.end_line();

        let prefix_width = visible_width(prefix);
        let widths = self.lines[first..].iter().map(|line| visible_width(line));
        let width = widths.max().unwrap_or(0).saturating_sub(prefix_width);
        self.write(prefix);
        self.write_line(&marked(Mark::Line, vec![Item::Char(underline); width]));
    }

    fn write_text(&mut self, spans: &[Span], prefix: &[Item], continuation_prefix: &[Item]) {
        if !spans.is_empty() {
            let text = self.format_spans(spans);
            self.write_wrapped_text(&text, prefix, continuation_prefix);
        }
        self.end_line();
    }

    fn bold(&self, text: Text) -> Text {
        let mark = Mark::Style(InlineStyle::Bold);
        if self.has_mark(mark) {
            marked(mark, text)
        } else {
            text
        }
    }

    fn format_spans(&mut self, spans: &[Span]) -> Text {
        let mut text = Vec::new();
        for span in spans {
            self.format_span(span, &mut text);
        }
        text
    }

    fn format_span(&mut self, span: &Span, text: &mut Text) {
        if footnotes::is_reference(span) {
            match self.reference_index(span) {
                Some(index) => self.push_reference_index(text, index),
                None => push_text(text, &format!("[{}]", span.text)),
            }
            return;
        }
        if span.style != InlineStyle::Link {
            self.begin_style(span.style, text);
            self.format_content(span, text);
            self.end_style(span.style, text);
            return;
        }
        let Some(target) = &span.link_target else {
            return self.format_content(span, text);
        };

        let index = self.reference_index(span);
        self.format_link(target, text, |layout, text| {
            if span.has_content() {
                layout.format_content(span, text);
            } else {
                // A bare autolink shows its own target as the link text.
                push_text(text, target);
            }
        });
        if let Some(index) = index {
            self.push_reference_index(text, index);
        }
    }

    fn format_content(&mut self, span: &Span, text: &mut Text) {
        push_text(text, &span.text);
        for child in &span.children {
            self.format_span(child, text);
        }
    }

    /// Has `write` add the text of a link to `target`.
    fn format_link(
        &mut self,
        target: &str,
        text: &mut Text,
        write: impl FnOnce(&mut Self, &mut Text),
    ) {
        let mark = Mark::Link(self.links.len());
        self.links.push(target.to_string());
        self.begin_style(InlineStyle::Link, text);
        if self.has_mark(mark) {
            text.push(Item::Begin(mark));
        }
        write(self, text);
        if self.has_mark(mark) {
            text.push(Item::End(mark));
        }
        self.end_style(InlineStyle::Link, text);
    }

    fn begin_style(&mut self, style: InlineStyle, text: &mut Text) {
        if self.has_mark(Mark::Style(style)) {
            text.push(Item::Begin(Mark::Style(style)));
        }
        self.open_styles.push(style);
    }

    fn end_style(&mut self, style: InlineStyle, text: &mut Text) {
        self.open_styles.pop();
        if !self.has_mark(Mark::Style(style)) {
            return;
        }
        text.push(Item::End(Mark::Style(style)));
        // This has also ended the styles around it that end the same way, such as the
        // color of a link that contains code.
        let mut outer = self.open_styles.iter().rev();
        if let Some(outer) = outer.find(|outer| self.style.ends_with(**outer, style)) {
            text.push(Item::Begin(Mark::Style(*outer)));
        }
    }

    /// The number of the link target or footnote that a span refers to, if it has one.
    fn reference_index(&mut self, span: &Span) -> Option<usize> {
        let reference = match (span.style, &span.link_target) {
            (InlineStyle::Footnote, _) => {
                let key = footnotes::key(&span.text);
                self.footnotes.get(&key)?;
                Reference::Footnote(key)
            }
            (InlineStyle::Link, Some(target))
                if self.style.link_footnotes
                    && span.has_content()
                    && !is_mailto_with_matching_description(span, target) =>
            {
                Reference::Link(target.clone())
            }
            _ => return None,
        };
        Some(self.references.index_of(reference))
    }

    fn push_reference_index(&self, text: &mut Text, index: usize) {
        // Two superscript numbers in a row would look like a single one.
        let previous = text.iter().rev().find_map(|item| match item {
            Item::Char(ch) => Some(*ch),
            _ => None,
        });
        if self.style.link_index_format == LinkIndexFormat::SuperscriptArabic
            && previous.is_some_and(|ch| SUPERSCRIPTS.contains(&ch))
        {
            text.push(Item::Char(','));
        }
        text.extend(plain(&self.format_link_index(index)));
    }

    fn format_link_index(&self, index: usize) -> String {
        match self.style.link_index_format {
            LinkIndexFormat::SuperscriptArabic => superscript_number(index),
            LinkIndexFormat::Bracketed => format!("[{}]", index),
        }
    }

    fn write_wrapped_text(&mut self, text: &[Item], prefix: &[Item], continuation_prefix: &[Item]) {
        let mut active = Active::default();
        self.write(prefix);
        let mut width = visible_width(prefix);
        for (idx, line) in text.split(Item::is_line_break).enumerate() {
            if idx > 0 {
                self.write_line_break(continuation_prefix, &active);
                width = visible_width(continuation_prefix);
            }
            self.write_wrapped_line(line, width, continuation_prefix, &mut active);
        }
    }

    fn write_wrapped_line(
        &mut self,
        text: &[Item],
        initial_width: usize,
        continuation_prefix: &[Item],
        active: &mut Active,
    ) {
        let (indentation, text) = split_indentation(text);
        if text.is_empty() {
            return;
        }
        let mut current = spaces(indentation);
        let mut line_width = initial_width + indentation;
        let mut pending_whitespace: &[Item] = &[];

        for (is_whitespace, token) in tokens(text) {
            if is_whitespace {
                pending_whitespace = token;
                continue;
            }

            let word_width = visible_width(token);
            if current.is_empty() {
                pending_whitespace = &[];
            }

            if line_width + pending_whitespace.len() + word_width > self.width
                && !current.is_empty()
            {
                self.write(trim_end(&current));
                self.write_line_break(continuation_prefix, active);
                line_width = visible_width(continuation_prefix);
                current.clear();
                pending_whitespace = &[];
            }

            line_width += pending_whitespace.len() + word_width;
            current.extend_from_slice(pending_whitespace);
            current.extend_from_slice(token);
            pending_whitespace = &[];
            active.follow(token, self.style);
        }

        self.write(trim_end(&current));
    }

    fn write_line_break(&mut self, continuation_prefix: &[Item], active: &Active) {
        self.line.extend(active.close());
        self.end_line();
        self.write(continuation_prefix);
        self.line.extend(active.open());
    }
}

/// Adds text from the document.
fn push_text(items: &mut Text, text: &str) {
    items.extend(text.chars().map(printable).map(Item::Char));
}

fn superscript_number(index: usize) -> String {
    index
        .to_string()
        .chars()
        .map(|ch| {
            ch.to_digit(10)
                .and_then(|digit| SUPERSCRIPTS.get(digit as usize).copied())
                .unwrap_or(ch)
        })
        .collect()
}

fn is_mailto_with_matching_description(span: &Span, target: &str) -> bool {
    let Some(address) = target.strip_prefix("mailto:") else {
        return false;
    };

    let mut description = String::new();
    collect_visible_text(span, &mut description);
    !description.is_empty() && description.trim() == address.trim()
}

fn collect_visible_text(span: &Span, buffer: &mut String) {
    buffer.push_str(&span.text);
    for child in &span.children {
        collect_visible_text(child, buffer);
    }
}

fn blank_lines_before(previous_type: Option<ParagraphType>, current_type: ParagraphType) -> usize {
    match current_type {
        ParagraphType::Header1 => 3,
        ParagraphType::Header2 => 3,
        ParagraphType::Header3 => 2,
        ParagraphType::Header4 | ParagraphType::Header5 | ParagraphType::Header6 => 2,
        ParagraphType::HorizontalRule => 2,
        _ => match previous_type {
            Some(_) => 1,
            None => 0,
        },
    }
}

fn blank_lines_after(paragraph_type: ParagraphType) -> usize {
    match paragraph_type {
        ParagraphType::Header1 => 3,
        ParagraphType::Header2 => 2,
        ParagraphType::Header3 => 1,
        ParagraphType::Header4 | ParagraphType::Header5 | ParagraphType::Header6 => 1,
        ParagraphType::HorizontalRule => 2,
        _ => 0,
    }
}

/// Chooses a rendered width for each table column so the whole table fits
/// within `content_budget` visible columns (the space left for cell content
/// after borders and padding).
///
/// The strategy is "min-content plus proportional slack":
///
/// 1. If every column can take its natural (preferred) width, do so — the
///    table already fits and nothing wraps.
/// 2. Otherwise, give each column at least its minimum (longest-word) width and
///    distribute the remaining slack proportionally to how much each column
///    *wants* to grow (`natural - minimum`). Wide "description" columns absorb
///    most of the slack and wrap; narrow columns stay compact.
/// 3. If even the minimum widths do not fit, fall back to splitting the budget
///    proportionally to the natural widths (flooring each column at one
///    column) and let cell wrapping hard-break overlong words.
pub(super) fn allocate_table_widths(
    natural: &[usize],
    minimum: &[usize],
    content_budget: usize,
) -> Vec<usize> {
    let column_count = natural.len();
    if column_count == 0 {
        return Vec::new();
    }

    let natural_total: usize = natural.iter().sum();
    if natural_total <= content_budget {
        return natural.to_vec();
    }

    let minimum_total: usize = minimum.iter().sum();
    if minimum_total <= content_budget {
        let slack = content_budget - minimum_total;
        let wants: Vec<usize> = (0..column_count)
            .map(|i| natural[i].saturating_sub(minimum[i]))
            .collect();
        let extra = proportional_split(slack, &wants);
        return (0..column_count).map(|i| minimum[i] + extra[i]).collect();
    }

    let mut widths = proportional_split(content_budget, natural);
    enforce_floor_one(&mut widths);
    widths
}

/// Distributes `amount` across buckets proportionally to `weights`, using the
/// largest-remainder method so the parts sum to exactly `amount`. When all
/// weights are zero the amount is spread as evenly as possible.
pub(super) fn proportional_split(amount: usize, weights: &[usize]) -> Vec<usize> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }

    let total: usize = weights.iter().sum();
    let mut out = vec![0usize; n];

    if total == 0 {
        let base = amount / n;
        for slot in out.iter_mut() {
            *slot = base;
        }
        let mut remainder = amount - base * n;
        let mut i = 0;
        while remainder > 0 {
            out[i % n] += 1;
            remainder -= 1;
            i += 1;
        }
        return out;
    }

    let mut assigned = 0usize;
    let mut remainders: Vec<(usize, usize)> = Vec::with_capacity(n);
    for (i, &weight) in weights.iter().enumerate() {
        let numerator = amount * weight;
        out[i] = numerator / total;
        assigned += out[i];
        remainders.push((numerator % total, i));
    }

    let mut leftover = amount.saturating_sub(assigned);
    // Hand the leftover to the columns with the largest fractional parts.
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, i) in remainders {
        if leftover == 0 {
            break;
        }
        out[i] += 1;
        leftover -= 1;
    }

    out
}

/// Ensures no column is allocated zero width, stealing a column from the
/// currently widest column where possible.
fn enforce_floor_one(widths: &mut [usize]) {
    for i in 0..widths.len() {
        if widths[i] == 0 {
            if let Some(victim) = (0..widths.len())
                .filter(|&j| widths[j] > 1)
                .max_by_key(|&j| widths[j])
            {
                widths[victim] -= 1;
            }
            widths[i] = 1;
        }
    }
}
