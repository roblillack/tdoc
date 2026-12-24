//! Render documents to formatted plain text suitable for terminals or logs.

use crate::footnotes::{self, Footnotes};
use crate::metadata::Metadata;
use crate::{
    AlertKind, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, ParagraphType,
    Span, TableRow,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SUPERSCRIPTS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];
const DEFAULT_WRAP_WIDTH: usize = 72;
const DEFAULT_QUOTE_PREFIX: &str = "| ";
const DEFAULT_UNORDERED_LIST_ITEM_PREFIX: &str = " • ";

static ANSI_ESCAPE_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\x1b\[[0-9;]*m").expect("valid ANSI escape regex"));
static OSC8_SEQUENCE_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\x1b]8;([^;]*);([^\x1b]*)\x1b\\").expect("valid OSC8 regex"));
static OSC8_ESCAPE_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\x1b]8;[^\x1b]*\x1b\\").expect("valid OSC8 escape regex"));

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

/// Substitutes the [`control_picture`] of every non-printable character in text
/// that came out of the *document*, so it can never act on the terminal.
///
/// A terminal reads control characters as commands, and this formatter's whole
/// output language is built from them: `\x1b[1m` for bold, OSC 8 for hyperlinks.
/// Text carrying its own escape sequence would therefore be executed rather than
/// shown — a note containing `\x1b[31m` would recolor the rest of the page — and
/// even a lone `ESC` corrupts the layout, because both the wrapper here and the
/// pager's own parser treat one as the start of a zero-width sequence and swallow
/// the characters behind it. Substituting keeps the character visible, one cell
/// wide, and inert.
///
/// Borrows unchanged in the overwhelmingly common case that there is nothing to
/// substitute. The mapping is one char in, one char out, so a substituted string
/// still measures and wraps exactly like the original.
///
/// This is deliberately applied at the few points where document strings enter
/// the output — never to a string this formatter has already decorated, whose
/// escape sequences are meant for the terminal.
fn printable(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|ch| control_picture(ch).is_some()) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|ch| control_picture(ch).unwrap_or(ch))
            .collect(),
    )
}

/// The number of spaces at the start of a line, and the rest of it. Non-breaking ones count
/// as well: they are how HTML indents a line.
fn split_indentation(text: &str) -> (usize, &str) {
    let rest = text.trim_start_matches([' ', '\u{a0}']);
    let indentation = &text[..text.len() - rest.len()];
    (indentation.chars().count(), rest)
}

/// The columns that a character of a code block takes up. Tabs count as one.
fn code_char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(1)
}

/// Replaces tabs with spaces up to the next multiple of 8 columns.
fn expand_tabs(line: &str) -> Cow<'_, str> {
    const TAB_WIDTH: usize = 8;
    if !line.contains('\t') {
        return Cow::Borrowed(line);
    }
    let mut expanded = String::new();
    let mut column = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let width = TAB_WIDTH - column % TAB_WIDTH;
            expanded.push_str(&" ".repeat(width));
            column += width;
        } else {
            expanded.push(ch);
            column += code_char_width(ch);
        }
    }
    Cow::Owned(expanded)
}

#[derive(Clone, Debug, Default)]
/// Opening and closing escape sequences for a particular style. Both are empty by default.
pub struct StyleTags {
    pub begin: String,
    pub end: String,
}

impl StyleTags {
    pub fn new(begin: impl Into<String>, end: impl Into<String>) -> Self {
        Self {
            begin: begin.into(),
            end: end.into(),
        }
    }

    fn apply(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        format!("{}{}{}", self.begin, text, self.end)
    }
}

/// Controls how the numbers of link targets and footnotes are rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkIndexFormat {
    /// Render inline link markers as superscript-style Arabic numerals.
    #[default]
    SuperscriptArabic,
    /// Render inline link markers as bracketed numbers such as `[1]`.
    Bracketed,
}

/// Glyphs used to draw the lines and junctions of a rendered table grid.
///
/// Two presets are provided: [`TableBorders::ascii`] uses the portable `+`,
/// `-`, and `|` characters (suitable for plain-text exports), while
/// [`TableBorders::unicode`] uses box-drawing characters for terminals that
/// support them.
#[derive(Clone)]
pub struct TableBorders {
    pub horizontal: char,
    pub vertical: char,
    pub top_left: char,
    pub top_join: char,
    pub top_right: char,
    pub left_join: char,
    pub cross: char,
    pub right_join: char,
    pub bottom_left: char,
    pub bottom_join: char,
    pub bottom_right: char,
}

impl TableBorders {
    /// Portable borders built from `+`, `-`, and `|`.
    pub fn ascii() -> Self {
        Self {
            horizontal: '-',
            vertical: '|',
            top_left: '+',
            top_join: '+',
            top_right: '+',
            left_join: '+',
            cross: '+',
            right_join: '+',
            bottom_left: '+',
            bottom_join: '+',
            bottom_right: '+',
        }
    }

    /// Box-drawing borders for terminals that support Unicode.
    pub fn unicode() -> Self {
        Self {
            horizontal: '─',
            vertical: '│',
            top_left: '┌',
            top_join: '┬',
            top_right: '┐',
            left_join: '├',
            cross: '┼',
            right_join: '┤',
            bottom_left: '└',
            bottom_join: '┴',
            bottom_right: '┘',
        }
    }
}

#[derive(Clone)]
/// High-level configuration that influences how the [`Formatter`] renders output.
pub struct FormattingStyle {
    pub reset_styles: String,
    pub text_styles: HashMap<InlineStyle, StyleTags>,
    pub quote_prefix: String,
    pub unordered_list_item_prefix: String,
    pub wrap_width: usize,
    pub left_padding: usize,
    /// When set, wrap link text in OSC 8 control sequences so supporting terminals emit clickable hyperlinks.
    pub enable_osc8_hyperlinks: bool,
    /// Selects the text marker style used for numbering links when hyperlinks require an inline index.
    pub link_index_format: LinkIndexFormat,
    /// When true, numbered link references are emitted after each section. Footnotes are
    /// always there, and share the numbers with the links.
    pub link_footnotes: bool,
    /// Glyphs used to draw table borders.
    pub table_borders: TableBorders,
    /// What to put on the left of alerts, in the order of [`AlertKind::ALL`]. Without it,
    /// alerts have a `|` on each side.
    pub alert_prefixes: Option<[String; 5]>,
    /// The same for all other kinds of alerts. It is only used if there are `alert_prefixes`.
    pub other_alert_prefix: String,
    /// The characters that headings of level 2 and 3 are underlined with.
    pub heading_underlines: [char; 2],
    /// The character that the lines above and below code blocks consist of.
    pub code_block_line: char,
    /// Whether the line above a code block contains its language.
    pub show_code_language: bool,
    /// The style of the lines of headings and code blocks, and of `quote_prefix`.
    pub line_style: StyleTags,
    /// The style of code blocks, including their lines. If there is one, code blocks are
    /// filled up to the wrap width, so that it can have a background color.
    pub code_block_style: StyleTags,
}

impl Default for FormattingStyle {
    fn default() -> Self {
        Self {
            reset_styles: String::new(),
            text_styles: HashMap::new(),
            quote_prefix: DEFAULT_QUOTE_PREFIX.to_string(),
            unordered_list_item_prefix: DEFAULT_UNORDERED_LIST_ITEM_PREFIX.to_string(),
            wrap_width: DEFAULT_WRAP_WIDTH,
            left_padding: 0,
            enable_osc8_hyperlinks: false,
            link_index_format: LinkIndexFormat::default(),
            link_footnotes: true,
            table_borders: TableBorders::ascii(),
            alert_prefixes: None,
            other_alert_prefix: String::new(),
            heading_underlines: ['=', '-'],
            code_block_line: '-',
            show_code_language: false,
            line_style: StyleTags::default(),
            code_block_style: StyleTags::default(),
        }
    }
}

impl FormattingStyle {
    /// Creates a plain ASCII style without color or terminal escape sequences.
    pub fn ascii() -> Self {
        Self::default()
    }

    /// Creates a style that emits ANSI escape codes for bold, italic, and other emphasis.
    ///
    /// The colors are those for dark terminals, but code blocks have no background. Use
    /// [`Self::set_light_background`] if the background of the terminal is known.
    pub fn ansi() -> Self {
        let mut text_styles = HashMap::new();
        text_styles.insert(InlineStyle::Bold, StyleTags::new("\x1b[1m", "\x1b[22m"));
        text_styles.insert(InlineStyle::Italic, StyleTags::new("\x1b[3m", "\x1b[23m"));
        text_styles.insert(
            InlineStyle::Highlight,
            StyleTags::new("\x1b[7m", "\x1b[27m"),
        );
        text_styles.insert(
            InlineStyle::Underline,
            StyleTags::new("\x1b[4m", "\x1b[24m"),
        );
        text_styles.insert(InlineStyle::Strike, StyleTags::new("\x1b[9m", "\x1b[29m"));

        let mut style = Self {
            reset_styles: "\x1b[0m".to_string(),
            text_styles,
            quote_prefix: "▌ ".to_string(),
            unordered_list_item_prefix: DEFAULT_UNORDERED_LIST_ITEM_PREFIX.to_string(),
            wrap_width: DEFAULT_WRAP_WIDTH,
            left_padding: 0,
            enable_osc8_hyperlinks: true,
            link_index_format: LinkIndexFormat::default(),
            link_footnotes: true,
            table_borders: TableBorders::unicode(),
            alert_prefixes: None,
            other_alert_prefix: String::new(),
            heading_underlines: ['═', '─'],
            code_block_line: '─',
            show_code_language: true,
            line_style: StyleTags::default(),
            code_block_style: StyleTags::default(),
        };
        style.set_text_colors(false);
        style
    }

    /// Adapts the colors of an [ANSI style](Self::ansi) to the background of the terminal,
    /// and gives code blocks a background that is close to it.
    pub fn set_light_background(&mut self, is_light: bool) {
        self.set_text_colors(is_light);
        let gray = if is_light { 255 } else { 236 };
        self.code_block_style = StyleTags::new(format!("\x1b[48;5;{gray}m"), "\x1b[49m");
    }

    fn set_text_colors(&mut self, is_light: bool) {
        // Dimming leaves too little contrast on a light background.
        let (blue, magenta, gray) = if is_light {
            (34, 35, "90")
        } else {
            (94, 95, "2;37")
        };
        for (style, color) in [(InlineStyle::Link, blue), (InlineStyle::Code, magenta)] {
            let tags = StyleTags::new(format!("\x1b[{color}m"), "\x1b[39m");
            self.text_styles.insert(style, tags);
        }
        self.line_style = StyleTags::new(format!("\x1b[{gray}m"), "\x1b[22;39m");
        // Blue, green, magenta, yellow, and red.
        let alert_colors = if is_light {
            [34, 32, 35, 33, 31]
        } else {
            [94, 92, 95, 93, 91]
        };
        self.alert_prefixes = Some(alert_colors.map(|color| format!("\x1b[{color}m▌\x1b[39m ")));
        self.other_alert_prefix = format!("\x1b[{gray}m▌\x1b[22;39m ");
    }
}

/// Pretty-prints [`Document`] trees using the supplied [`FormattingStyle`].
///
/// # Examples
///
/// ```
/// use tdoc::{Document, Paragraph, Span};
/// use tdoc::formatter::Formatter;
///
/// let doc = Document::new().with_paragraphs(vec![
///     Paragraph::new_text().with_content(vec![Span::new_text("Hello")])
/// ]);
///
/// let mut output = Vec::new();
/// Formatter::new_ascii(&mut output).write_document(&doc).unwrap();
/// assert_eq!(String::from_utf8(output).unwrap(), "Hello\n");
/// ```
pub struct Formatter<W: Write> {
    pub style: FormattingStyle,
    writer: W,
    references: References,
    /// Those of the document that is being written.
    footnotes: Footnotes,
    next_hyperlink_id: usize,
    /// The styles around the span that is being formatted.
    open_styles: Vec<InlineStyle>,
    /// That of the document that is being written.
    metadata: Option<Metadata>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct Osc8Link {
    id: Option<String>,
    target: String,
}

impl Osc8Link {
    fn new(id: Option<String>, target: impl Into<String>) -> Self {
        Self {
            id,
            target: target.into(),
        }
    }
}

impl<W: Write> Formatter<W> {
    /// Creates a formatter over the given writer with the provided style.
    pub fn new(writer: W, style: FormattingStyle) -> Self {
        Self {
            writer,
            style,
            references: References::default(),
            footnotes: Footnotes::default(),
            next_hyperlink_id: 1,
            open_styles: Vec::new(),
            metadata: None,
        }
    }

    /// Creates a formatter that produces plain ASCII output.
    pub fn new_ascii(writer: W) -> Self {
        Self::new(writer, FormattingStyle::ascii())
    }

    /// Creates a formatter that emits ANSI escape sequences for styling.
    pub fn new_ansi(writer: W) -> Self {
        Self::new(writer, FormattingStyle::ansi())
    }

    /// Writes the entire document into the wrapped writer.
    pub fn write_document(&mut self, document: &Document) -> std::io::Result<()> {
        self.next_hyperlink_id = 1;
        self.metadata = document.metadata.clone();
        let indent = " ".repeat(self.style.left_padding);
        self.references = References::default();
        let mut paragraphs = Cow::Borrowed(document.paragraphs.as_slice());
        self.footnotes = if footnotes::has_footnotes(&paragraphs) {
            Footnotes::take_from(paragraphs.to_mut())
        } else {
            Footnotes::default()
        };
        self.write_paragraphs(&paragraphs, &indent, &indent, &indent)?;
        self.add_unused_footnotes();
        self.flush_references(&indent)?;

        // Write reset styles if we have any
        if !self.style.reset_styles.is_empty() {
            write!(self.writer, "{}", self.style.reset_styles)?;
        }

        Ok(())
    }

    fn write_paragraphs(
        &mut self,
        paragraphs: &[Paragraph],
        prefix: &str,
        continuation_prefix: &str,
        blank_line_prefix: &str,
    ) -> std::io::Result<()> {
        self.write_paragraphs_with_prefixes(
            paragraphs,
            &[],
            prefix,
            continuation_prefix,
            blank_line_prefix,
        )
    }

    fn write_paragraphs_with_prefixes(
        &mut self,
        paragraphs: &[Paragraph],
        first_line_prefixes: &[&str],
        default_first_line_prefix: &str,
        continuation_prefix: &str,
        blank_line_prefix: &str,
    ) -> std::io::Result<()> {
        let mut previous_type: Option<ParagraphType> = None;

        for (idx, paragraph) in paragraphs.iter().enumerate() {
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
                self.flush_references(blank_line_prefix)?
            } else {
                false
            };
            let previous_after = previous_type
                .map(|ty| self.blank_lines_after(ty))
                .unwrap_or(0);
            let mut blank_lines = self.blank_lines_before(previous_type, paragraph_type);
            if flushed_links && blank_lines > 0 {
                blank_lines -= 1;
            }
            self.write_blank_lines_with_prefix(blank_line_prefix, previous_after.max(blank_lines))?;
            let paragraph_prefix = if idx < first_line_prefixes.len() {
                first_line_prefixes[idx]
            } else {
                default_first_line_prefix
            };

            self.write_paragraph(
                paragraph,
                paragraph_prefix,
                continuation_prefix,
                blank_line_prefix,
            )?;
            previous_type = Some(paragraph_type);
        }

        if let Some(last_type) = previous_type {
            self.write_blank_lines_with_prefix(
                blank_line_prefix,
                self.blank_lines_after(last_type),
            )?;
        }

        Ok(())
    }

    /// Writes the list of link targets and footnotes that the text since the last one
    /// refers to.
    fn flush_references(&mut self, prefix: &str) -> std::io::Result<bool> {
        // A footnote can have headings, too.
        if self.references.is_flushing || self.references.pending.is_empty() {
            return Ok(false);
        }

        // What the footnotes refer to is in the same list.
        self.add_nested_references();
        self.references.is_flushing = true;
        let references = self.references.pending.clone();

        self.write_blank_lines_with_prefix(prefix, 1)?;
        let max_label_width = self.format_link_index(references.len()).chars().count();
        for (idx, reference) in references.iter().enumerate() {
            let label = self.link_label(idx + 1, max_label_width);
            let first_prefix = format!("{}{}", prefix, label);
            let continuation_prefix = format!("{}{}", prefix, " ".repeat(label.chars().count()));
            match reference {
                Reference::Link(target) => {
                    let shown = printable(target);
                    let text = if self.style.enable_osc8_hyperlinks {
                        let hyperlink = self.next_osc8_link(target);
                        self.osc8_wrap(&hyperlink, &shown)
                    } else {
                        shown.into_owned()
                    };
                    let text = match self.style.text_styles.get(&InlineStyle::Link) {
                        Some(tags) => format!("{}{}{}", tags.begin, text, tags.end),
                        None => text,
                    };
                    self.write_wrapped_text(&[text], &first_prefix, &continuation_prefix)?;
                    writeln!(self.writer)?;
                }
                Reference::Footnote(key) => {
                    let children = self.footnotes.get(key).unwrap_or_default().to_vec();
                    if children.is_empty() {
                        writeln!(self.writer, "{}", first_prefix.trim_end())?;
                    }
                    self.write_paragraphs_with_prefixes(
                        &children,
                        &[first_prefix.as_str()],
                        &continuation_prefix,
                        &continuation_prefix,
                        &continuation_prefix,
                    )?;
                }
            }
        }

        self.references.pending.clear();
        self.references.indices.clear();
        self.references.is_flushing = false;
        Ok(true)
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
        prefix: &str,
        continuation_prefix: &str,
        blank_line_prefix: &str,
    ) -> std::io::Result<()> {
        match paragraph.paragraph_type() {
            ParagraphType::Header1 => {
                self.write_header1_paragraph(paragraph.content(), prefix)?;
            }
            ParagraphType::Header2 => {
                self.write_header2_paragraph(paragraph.content(), prefix)?;
            }
            ParagraphType::Header3 => {
                self.write_header3_paragraph(paragraph.content(), prefix)?;
            }
            ParagraphType::Header4 | ParagraphType::Header5 | ParagraphType::Header6 => {
                self.write_lower_header_paragraph(paragraph.content(), prefix)?;
            }
            ParagraphType::Text => {
                self.write_text_paragraph(paragraph.content(), prefix, continuation_prefix)?;
            }
            ParagraphType::CodeBlock => {
                self.write_code_block_paragraph(
                    paragraph.content(),
                    paragraph.language(),
                    prefix,
                    continuation_prefix,
                )?;
            }
            ParagraphType::Alert => {
                self.write_alert(paragraph, prefix, continuation_prefix)?;
            }
            ParagraphType::Quote => {
                // Only the first line may contain the marker of a list item.
                let quote_prefix = self.style.line_style.apply(&self.style.quote_prefix);
                let first_prefix = format!("{prefix}{quote_prefix}");
                let quote_continuation = format!("{continuation_prefix}{quote_prefix}");

                self.write_paragraphs_with_prefixes(
                    paragraph.children(),
                    &[first_prefix.as_str()],
                    &quote_continuation,
                    &quote_continuation,
                    &quote_continuation,
                )?;
            }
            ParagraphType::UnorderedList => {
                for (idx, entry) in paragraph.entries().iter().enumerate() {
                    if idx > 0 {
                        self.write_blank_lines_with_prefix(blank_line_prefix, 1)?;
                    }

                    let base_prefix = continuation_prefix;
                    // The first line may contain the marker of an outer list item.
                    let first_prefix = if idx == 0 { prefix } else { base_prefix };
                    let bullet_prefix =
                        format!("{}{}", first_prefix, self.style.unordered_list_item_prefix);
                    let bullet_continuation = {
                        let desired_width = self.visible_width(&bullet_prefix);
                        let current_width = self.visible_width(base_prefix);
                        let mut continuation = base_prefix.to_string();
                        if desired_width > current_width {
                            continuation.push_str(&" ".repeat(desired_width - current_width));
                        }
                        continuation
                    };

                    self.write_paragraphs_with_prefixes(
                        entry,
                        &[bullet_prefix.as_str()],
                        &bullet_continuation,
                        &bullet_continuation,
                        &bullet_continuation,
                    )?;
                }
            }
            ParagraphType::OrderedList => {
                for (i, entry) in paragraph.entries().iter().enumerate() {
                    if i > 0 {
                        self.write_blank_lines_with_prefix(blank_line_prefix, 1)?;
                    }

                    let base_prefix = continuation_prefix;
                    let numbering_prefix = if i == 0 && prefix != continuation_prefix {
                        prefix
                    } else {
                        base_prefix
                    };

                    let bullet_prefix = format!("{}{:2}. ", numbering_prefix, i + 1);
                    let bullet_continuation = {
                        let desired_width = self.visible_width(&bullet_prefix);
                        let current_width = self.visible_width(base_prefix);
                        let mut continuation = base_prefix.to_string();
                        if desired_width > current_width {
                            continuation.push_str(&" ".repeat(desired_width - current_width));
                        }
                        continuation
                    };

                    self.write_paragraphs_with_prefixes(
                        entry,
                        &[bullet_prefix.as_str()],
                        &bullet_continuation,
                        &bullet_continuation,
                        &bullet_continuation,
                    )?;
                }
            }
            ParagraphType::Checklist => self.write_checklist_items(
                paragraph.checklist_items(),
                prefix,
                continuation_prefix,
            )?,
            ParagraphType::Table => {
                self.write_table_paragraph(paragraph.rows(), prefix, continuation_prefix)?;
            }
            ParagraphType::HorizontalRule => {
                self.write_horizontal_rule(prefix)?;
            }
            // These have been taken out of the document.
            ParagraphType::Footnote => {}
            ParagraphType::DefinitionList => {
                self.write_definition_list(
                    paragraph.definition_items(),
                    prefix,
                    continuation_prefix,
                    blank_line_prefix,
                )?;
            }
        }
        Ok(())
    }

    /// Renders an alert, which has a colored bar on its left, or else a line on each side.
    fn write_alert(
        &mut self,
        paragraph: &Paragraph,
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let prefix_width = self
            .visible_width(prefix)
            .max(self.visible_width(continuation_prefix));
        let width = self.style.wrap_width.saturating_sub(prefix_width);
        let alert_prefix = self.style.alert_prefixes.as_ref().map(|prefixes| {
            let index = AlertKind::ALL
                .iter()
                .position(|kind| Some(kind) == paragraph.alert());
            index
                .map_or(&self.style.other_alert_prefix, |index| &prefixes[index])
                .clone()
        });
        let borders_width = self.visible_width(alert_prefix.as_deref().unwrap_or("|  |"));
        let width = width.saturating_sub(borders_width).max(1);

        // The lines have to be complete before anything can be put on their right.
        let mut style = self.style.clone();
        style.wrap_width = width;
        let mut inner = Formatter {
            style,
            writer: Vec::new(),
            references: std::mem::take(&mut self.references),
            footnotes: std::mem::take(&mut self.footnotes),
            next_hyperlink_id: self.next_hyperlink_id,
            open_styles: Vec::new(),
            metadata: self.metadata.take(),
        };
        let children = paragraph.children_with_alert_title(inner.metadata.as_ref());
        let children = children.into_owned();
        let result = inner.write_paragraphs(&children, "", "", "");
        self.references = inner.references;
        self.footnotes = inner.footnotes;
        self.next_hyperlink_id = inner.next_hyperlink_id;
        self.metadata = inner.metadata;
        result?;

        let text = String::from_utf8_lossy(&inner.writer);
        for (idx, line) in text.trim_matches('\n').split('\n').enumerate() {
            let prefix = if idx == 0 {
                prefix
            } else {
                continuation_prefix
            };
            if let Some(alert_prefix) = &alert_prefix {
                writeln!(self.writer, "{prefix}{alert_prefix}{line}")?;
            } else {
                let space = " ".repeat(width.saturating_sub(self.visible_width(line)));
                writeln!(self.writer, "{prefix}| {line}{space} |")?;
            }
        }
        Ok(())
    }

    /// Renders a definition list: each term sits at the left margin (emphasized
    /// in bold when the style emits ANSI) with its definition indented beneath
    /// it, and a blank line separates groups.
    fn write_definition_list(
        &mut self,
        items: &[DefinitionItem],
        prefix: &str,
        continuation_prefix: &str,
        blank_line_prefix: &str,
    ) -> std::io::Result<()> {
        let definition_indent = format!("{}    ", continuation_prefix);

        for (item_idx, item) in items.iter().enumerate() {
            if item_idx > 0 {
                self.write_blank_lines_with_prefix(blank_line_prefix, 1)?;
            }

            for (term_idx, term) in item.terms.iter().enumerate() {
                let term_prefix = if item_idx == 0 && term_idx == 0 {
                    prefix
                } else {
                    continuation_prefix
                };
                // Emphasize the term in bold. In ASCII the bold style carries no
                // escapes, so the term renders as plain text.
                let bold_term =
                    vec![Span::new_styled(InlineStyle::Bold).with_children(term.clone())];
                self.write_text_paragraph(&bold_term, term_prefix, continuation_prefix)?;
            }

            // Render the whole definition as one block so its paragraphs are
            // separated by the usual blank line (the first sits directly under
            // the term, with no blank line between term and definition).
            self.write_paragraphs(
                &item.definition,
                &definition_indent,
                &definition_indent,
                &definition_indent,
            )?;
        }
        Ok(())
    }

    /// Renders a horizontal rule: a dim, centered run of Unicode line
    /// characters split by a spaced bullet (`───── • ─────`). The dim styling is
    /// only applied when the style emits ANSI escapes; plain ASCII output leaves
    /// the glyphs unstyled.
    fn write_horizontal_rule(&mut self, prefix: &str) -> std::io::Result<()> {
        // Ten line characters (five per side) around a spaced, centered bullet.
        const HALF: &str = "─────";
        let rule = format!("{HALF} • {HALF}");

        let prefix_width = self.visible_width(prefix);
        let available_width = self.style.wrap_width.saturating_sub(prefix_width);
        let rule_width = self.visible_width(&rule);
        let padding = available_width.saturating_sub(rule_width) / 2;

        // The ANSI style carries a non-empty reset sequence; plain ASCII does
        // not, which is how we know whether dim escapes are meaningful here.
        let dim = !self.style.reset_styles.is_empty();

        write!(self.writer, "{}", prefix)?;
        for _ in 0..padding {
            write!(self.writer, " ")?;
        }
        if dim {
            write!(self.writer, "\x1b[2m")?;
        }
        write!(self.writer, "{}", rule)?;
        if dim {
            write!(self.writer, "\x1b[22m")?;
        }
        writeln!(self.writer)?;
        Ok(())
    }

    fn write_table_paragraph(
        &mut self,
        rows: &[TableRow],
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }

        let column_count = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
        if column_count == 0 {
            return Ok(());
        }

        // Pre-render each cell to its formatted string representation. Newlines
        // within cell content are flattened to spaces; line breaks are
        // re-introduced later by wrapping each cell to its column width.
        let mut cell_text: Vec<Vec<String>> = Vec::with_capacity(rows.len());
        let mut header_flags: Vec<Vec<bool>> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut texts = Vec::with_capacity(column_count);
            let mut flags = Vec::with_capacity(column_count);
            for col in 0..column_count {
                let (rendered, is_header) = match row.cells.get(col) {
                    Some(cell) => {
                        let mut parts = Vec::new();
                        for span in &cell.content {
                            self.collect_formatted_text(span, &mut parts)?;
                        }
                        let mut joined = String::new();
                        for part in parts {
                            if part == "\n" {
                                joined.push(' ');
                            } else {
                                joined.push_str(&part);
                            }
                        }
                        (joined, cell.is_header)
                    }
                    None => (String::new(), false),
                };
                texts.push(rendered);
                flags.push(is_header);
            }
            cell_text.push(texts);
            header_flags.push(flags);
        }

        // Each column has a natural (preferred) width — the widest single-line
        // cell — and a minimum width — the widest unbreakable word. The
        // minimum keeps a column from shrinking so far that a word no longer
        // fits, unless even the minimums cannot fit the available width.
        let mut natural = vec![0usize; column_count];
        let mut minimum = vec![0usize; column_count];
        for row in &cell_text {
            for (col, text) in row.iter().enumerate() {
                let w = self.visible_width(text);
                if w > natural[col] {
                    natural[col] = w;
                }
                let longest_word = self.longest_word_width(text);
                if longest_word > minimum[col] {
                    minimum[col] = longest_word;
                }
            }
        }

        // Work out how much horizontal space the table may occupy. Each column
        // contributes its content plus three structural characters (two
        // padding spaces and a trailing border); the table also has a single
        // leading border.
        let prefix_width = self
            .visible_width(prefix)
            .max(self.visible_width(continuation_prefix));
        let structural = 3 * column_count + 1;
        let available = self.style.wrap_width.saturating_sub(prefix_width);
        let content_budget = available.saturating_sub(structural);

        let widths = allocate_table_widths(&natural, &minimum, content_budget);

        // Wrap every cell to its assigned column width up front so we know how
        // many physical lines each row needs.
        let mut wrapped: Vec<Vec<Vec<String>>> = Vec::with_capacity(cell_text.len());
        for (row_idx, row) in cell_text.iter().enumerate() {
            let mut wrapped_row = Vec::with_capacity(column_count);
            for (col, text) in row.iter().enumerate() {
                let styled = if header_flags[row_idx][col] {
                    self.apply_bold(text)
                } else {
                    text.clone()
                };
                wrapped_row.push(self.wrap_formatted_to_width(&styled, widths[col]));
            }
            wrapped.push(wrapped_row);
        }

        let border_prefix = continuation_prefix.to_string();
        let vertical = self.style.table_borders.vertical;

        // Build the three horizontal rules (top, between rows, bottom). They
        // share the same column segments and differ only in their corner and
        // junction glyphs: the box-drawing preset gives each rule its proper
        // corners, while the ASCII preset renders every junction as `+`.
        let (top_rule, separator_rule, bottom_rule) = {
            let borders = &self.style.table_borders;
            let rule = |left: char, join: char, right: char| {
                let mut s = String::new();
                s.push(left);
                for (i, &w) in widths.iter().enumerate() {
                    if i > 0 {
                        s.push(join);
                    }
                    s.push_str(&borders.horizontal.to_string().repeat(w + 2));
                }
                s.push(right);
                s
            };
            (
                rule(borders.top_left, borders.top_join, borders.top_right),
                rule(borders.left_join, borders.cross, borders.right_join),
                rule(
                    borders.bottom_left,
                    borders.bottom_join,
                    borders.bottom_right,
                ),
            )
        };

        writeln!(self.writer, "{}{}", prefix, top_rule)?;

        let last_row = wrapped.len().saturating_sub(1);
        for (row_idx, wrapped_row) in wrapped.iter().enumerate() {
            let row_height = wrapped_row
                .iter()
                .map(|cell| cell.len())
                .max()
                .unwrap_or(1)
                .max(1);
            for line_idx in 0..row_height {
                write!(self.writer, "{}{}", border_prefix, vertical)?;
                for (col, cell_lines) in wrapped_row.iter().enumerate() {
                    let text = cell_lines.get(line_idx).map(String::as_str).unwrap_or("");
                    let visible = self.visible_width(text);
                    let pad = widths[col].saturating_sub(visible);
                    write!(self.writer, " {}{} {}", text, " ".repeat(pad), vertical)?;
                }
                writeln!(self.writer)?;
            }
            let rule = if row_idx == last_row {
                &bottom_rule
            } else {
                &separator_rule
            };
            writeln!(self.writer, "{}{}", border_prefix, rule)?;
        }

        Ok(())
    }

    /// Returns the visible width of the widest whitespace-delimited word in
    /// `text`, ignoring any embedded ANSI/OSC8 escape sequences.
    fn longest_word_width(&self, text: &str) -> usize {
        self.tokenize_for_wrap(text)
            .into_iter()
            .filter(|(is_whitespace, _)| !is_whitespace)
            .map(|(_, token)| self.visible_width(&token))
            .max()
            .unwrap_or(0)
    }

    /// Word-wraps already-formatted text (which may embed ANSI/OSC8 escape
    /// sequences) to the given visible `width`, returning one string per
    /// physical line. Active styles and hyperlinks are closed at the end of a
    /// line and reopened at the start of the next so each line stands on its
    /// own — important because table cells are padded and bordered
    /// independently. Words wider than `width` are hard-broken.
    fn wrap_formatted_to_width(&self, text: &str, width: usize) -> Vec<String> {
        let width = width.max(1);
        let mut lines: Vec<String> = Vec::new();
        let mut active_styles: Vec<InlineStyle> = Vec::new();
        let mut active_osc_links: Vec<Osc8Link> = Vec::new();

        let mut current = String::new();
        let mut current_width = 0usize;
        let mut pending_whitespace = 0usize;

        for (is_whitespace, token) in self.tokenize_for_wrap(text) {
            if is_whitespace {
                pending_whitespace += token.chars().count();
                continue;
            }

            let mut word = token;
            loop {
                let word_width = self.visible_width(&word);
                let whitespace_width = if current_width == 0 {
                    0
                } else {
                    pending_whitespace
                };

                if current_width + whitespace_width + word_width <= width {
                    if whitespace_width > 0 {
                        current.push_str(&" ".repeat(whitespace_width));
                        current_width += whitespace_width;
                    }
                    pending_whitespace = 0;
                    current.push_str(&word);
                    current_width += word_width;
                    self.update_active_styles_from_text(&word, &mut active_styles);
                    self.update_active_osc_links_from_text(&word, &mut active_osc_links);
                    break;
                }

                // The word does not fit. If the line already has content, end
                // it and retry the word on a fresh line.
                if current_width > 0 {
                    current.push_str(&self.close_active(&active_styles, &active_osc_links));
                    lines.push(std::mem::take(&mut current));
                    current = self.open_active(&active_styles, &active_osc_links);
                    current_width = 0;
                    pending_whitespace = 0;
                    continue;
                }

                // The line is empty yet the word is still too wide: hard-break
                // it so the column never overflows.
                let (head, tail) = self.split_at_visible_width(&word, width);
                if head.is_empty() {
                    // Safety valve: never loop forever on unsplittable input.
                    current.push_str(&word);
                    self.update_active_styles_from_text(&word, &mut active_styles);
                    self.update_active_osc_links_from_text(&word, &mut active_osc_links);
                    current_width = self.visible_width(&current);
                    pending_whitespace = 0;
                    break;
                }
                self.update_active_styles_from_text(&head, &mut active_styles);
                self.update_active_osc_links_from_text(&head, &mut active_osc_links);
                let mut finished = head;
                finished.push_str(&self.close_active(&active_styles, &active_osc_links));
                lines.push(finished);
                current = self.open_active(&active_styles, &active_osc_links);
                current_width = 0;
                pending_whitespace = 0;
                word = tail;
            }
        }

        if current_width > 0 || lines.is_empty() {
            lines.push(current);
        }

        lines
    }

    /// Builds the escape sequence that closes every currently-active style and
    /// hyperlink, mirroring [`Self::write_line_break`] but as a string.
    fn close_active(&self, active_styles: &[InlineStyle], active_osc_links: &[Osc8Link]) -> String {
        let mut out = String::new();
        for style in active_styles.iter().rev() {
            if let Some(tags) = self.style.text_styles.get(style) {
                out.push_str(&tags.end);
            }
        }
        if self.style.enable_osc8_hyperlinks {
            for _ in active_osc_links.iter().rev() {
                out.push_str(&self.osc8_end());
            }
        }
        out
    }

    /// Builds the escape sequence that re-opens every currently-active
    /// hyperlink and style at the start of a continuation line.
    fn open_active(&self, active_styles: &[InlineStyle], active_osc_links: &[Osc8Link]) -> String {
        let mut out = String::new();
        if self.style.enable_osc8_hyperlinks {
            for link in active_osc_links {
                out.push_str(&self.osc8_start(link));
            }
        }
        for style in active_styles {
            if let Some(tags) = self.style.text_styles.get(style) {
                out.push_str(&tags.begin);
            }
        }
        out
    }

    /// Splits `text` so the head occupies at most `max` visible columns,
    /// returning `(head, tail)`. Embedded escape sequences are copied without
    /// counting toward the width and are never split apart.
    fn split_at_visible_width(&self, text: &str, max: usize) -> (String, String) {
        let chars: Vec<char> = text.chars().collect();
        let mut head = String::new();
        let mut visible = 0usize;
        let mut i = 0usize;

        while i < chars.len() {
            let ch = chars[i];
            if ch == '\x1b' {
                let start = i;
                i += 1; // ESC
                if i < chars.len() && chars[i] == '[' {
                    i += 1;
                    while i < chars.len() {
                        let c = chars[i];
                        i += 1;
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else if i < chars.len() && chars[i] == ']' {
                    i += 1;
                    while i < chars.len() {
                        let c = chars[i];
                        if c == '\x07' {
                            i += 1;
                            break;
                        }
                        if c == '\x1b' {
                            i += 1;
                            if i < chars.len() && chars[i] == '\\' {
                                i += 1;
                            }
                            break;
                        }
                        i += 1;
                    }
                }
                head.extend(&chars[start..i]);
                continue;
            }

            let char_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            if visible + char_width > max && visible > 0 {
                break;
            }
            head.push(ch);
            visible += char_width;
            i += 1;
            if visible >= max {
                break;
            }
        }

        let tail: String = chars[i..].iter().collect();
        (head, tail)
    }

    fn write_checklist_items(
        &mut self,
        items: &[ChecklistItem],
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        for (idx, item) in items.iter().enumerate() {
            let prefix = if idx == 0 {
                prefix
            } else {
                continuation_prefix
            };
            self.write_checklist_item(item, prefix, continuation_prefix)?;
        }
        Ok(())
    }

    fn write_checklist_item(
        &mut self,
        item: &ChecklistItem,
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let marker = if item.checked { "[✓] " } else { "[ ] " };
        let first_prefix = format!("{}{}", prefix, marker);
        let continuation = format!(
            "{}{}",
            continuation_prefix,
            " ".repeat(marker.chars().count())
        );

        self.write_checklist_text(item, &first_prefix, &continuation)?;
        writeln!(self.writer)?;

        if !item.children.is_empty() {
            let child_prefix = continuation.clone();
            let child_continuation = continuation.clone();
            self.write_checklist_items(
                &item.children,
                child_prefix.as_str(),
                child_continuation.as_str(),
            )?;
        }

        Ok(())
    }

    fn write_code_block_paragraph(
        &mut self,
        spans: &[Span],
        language: Option<&str>,
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let language = language.filter(|_| self.style.show_code_language);
        self.write_code_block_fence(language, prefix)?;

        let mut code_text = Self::collect_code_text(spans);
        if !code_text.is_empty() {
            code_text = code_text.replace("\r\n", "\n").replace('\r', "\n");
            for line in code_text.split('\n') {
                // Terminals don't fill the space that a tab skips.
                let line = if self.style.code_block_style.begin.is_empty() {
                    Cow::Borrowed(line)
                } else {
                    expand_tabs(line)
                };
                self.write_hard_wrapped_code_line(&line, continuation_prefix)?;
            }
        }

        self.write_code_block_fence(None, continuation_prefix)?;
        Ok(())
    }

    fn write_hard_wrapped_code_line(
        &mut self,
        line: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let available_width = self
            .style
            .wrap_width
            .saturating_sub(self.visible_width(continuation_prefix))
            .max(1);

        if line.is_empty() {
            return self.write_code_block_row("", continuation_prefix);
        }

        let mut remaining = line;
        while !remaining.is_empty() {
            let mut end_idx = 0;
            let mut width = 0;
            for (idx, ch) in remaining.char_indices() {
                width += code_char_width(ch);
                if width > available_width && idx > 0 {
                    break;
                }
                end_idx = idx + ch.len_utf8();
            }

            let (chunk, rest) = remaining.split_at(end_idx);
            self.write_code_block_row(chunk, continuation_prefix)?;
            remaining = rest;
        }

        Ok(())
    }

    fn write_code_block_fence(
        &mut self,
        language: Option<&str>,
        prefix: &str,
    ) -> std::io::Result<()> {
        let width = self.code_block_width(prefix);
        let character = self.style.code_block_line;
        let mut line = String::new();
        if let Some(language) = language {
            let words: Vec<&str> = language.split_whitespace().collect();
            let title = format!("{character}{character} {} ", words.join(" "));
            // There is always some of the line on the right.
            (line, _) = self.split_at_visible_width(&printable(&title), width - 1);
        }
        let rest = width.saturating_sub(self.visible_width(&line));
        line.extend((0..rest).map(|_| character));
        let line = self.style.line_style.apply(&line);
        self.write_code_block_row(&line, prefix)
    }

    fn code_block_width(&self, prefix: &str) -> usize {
        const MIN_WIDTH: usize = 4;
        let available_width = self
            .style
            .wrap_width
            .saturating_sub(self.visible_width(prefix));
        available_width.max(MIN_WIDTH)
    }

    /// Writes a row of a code block, and fills it if code blocks have a style.
    fn write_code_block_row(&mut self, text: &str, prefix: &str) -> std::io::Result<()> {
        let StyleTags { begin, end } = &self.style.code_block_style;
        if begin.is_empty() {
            return writeln!(self.writer, "{prefix}{text}");
        }
        let width = self.code_block_width(prefix);
        let space = " ".repeat(width.saturating_sub(self.visible_width(text)));
        writeln!(self.writer, "{prefix}{begin}{text}{space}{end}")
    }

    fn collect_code_text(spans: &[Span]) -> String {
        let mut buffer = String::new();
        for span in spans {
            Self::append_plain_text(span, &mut buffer);
        }
        // Code is written through verbatim rather than via `push_text_fragment`,
        // so it needs the same protection (see [`printable`]).
        printable(&buffer).into_owned()
    }

    fn append_plain_text(span: &Span, buffer: &mut String) {
        if !span.text.is_empty() {
            buffer.push_str(&span.text);
        }
        for child in &span.children {
            Self::append_plain_text(child, buffer);
        }
    }

    fn write_blank_lines_with_prefix(&mut self, prefix: &str, count: usize) -> std::io::Result<()> {
        for _ in 0..count {
            if prefix.is_empty() {
                writeln!(self.writer)?;
            } else {
                writeln!(self.writer, "{}", prefix)?;
            }
        }
        Ok(())
    }

    fn blank_lines_before(
        &self,
        previous_type: Option<ParagraphType>,
        current_type: ParagraphType,
    ) -> usize {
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

    fn blank_lines_after(&self, paragraph_type: ParagraphType) -> usize {
        match paragraph_type {
            ParagraphType::Header1 => 3,
            ParagraphType::Header2 => 2,
            ParagraphType::Header3 => 1,
            ParagraphType::Header4 | ParagraphType::Header5 | ParagraphType::Header6 => 1,
            ParagraphType::HorizontalRule => 2,
            _ => 0,
        }
    }

    fn render_heading_text(&mut self, spans: &[Span]) -> std::io::Result<(String, usize)> {
        let mut parts = Vec::new();
        for span in spans {
            self.collect_formatted_text(span, &mut parts)?;
        }

        let mut combined = String::new();
        for part in parts {
            if part == "\n" {
                combined.push(' ');
            } else {
                combined.push_str(&part);
            }
        }

        let trimmed = combined.trim().to_string();
        if trimmed.is_empty() {
            return Ok((String::new(), 0));
        }

        let bold_text = self.apply_bold(&trimmed);
        let visible_width = self.visible_width(&bold_text);
        Ok((bold_text, visible_width))
    }

    fn write_header1_paragraph(&mut self, spans: &[Span], prefix: &str) -> std::io::Result<()> {
        let (bold_text, visible_width) = self.render_heading_text(spans)?;

        let prefix_width = self.visible_width(prefix);
        let available_width = self.style.wrap_width.saturating_sub(prefix_width);
        if visible_width <= available_width {
            let padding = if available_width > visible_width {
                (available_width - visible_width) / 2
            } else {
                0
            };

            write!(self.writer, "{}", prefix)?;
            for _ in 0..padding {
                write!(self.writer, " ")?;
            }
            write!(self.writer, "{}", bold_text)?;
            writeln!(self.writer)?;
        } else {
            let parts = vec![bold_text];
            self.write_wrapped_text(&parts, prefix, prefix)?;
            writeln!(self.writer)?;
        }

        Ok(())
    }

    fn write_header2_paragraph(&mut self, spans: &[Span], prefix: &str) -> std::io::Result<()> {
        let (bold_text, _) = self.render_heading_text(spans)?;
        let prefix_width = self.visible_width(prefix);
        let parts = vec![bold_text];
        let line_widths = self.measure_wrapped_lines(&parts, prefix_width, prefix_width);

        self.write_wrapped_text(&parts, prefix, prefix)?;
        writeln!(self.writer)?;

        let underline_width = line_widths.into_iter().max().unwrap_or(0);
        let line = self.styled_line(self.style.heading_underlines[0], underline_width);
        writeln!(self.writer, "{prefix}{line}")
    }

    fn write_header3_paragraph(&mut self, spans: &[Span], prefix: &str) -> std::io::Result<()> {
        let (bold_text, _) = self.render_heading_text(spans)?;
        let prefix_width = self.visible_width(prefix);
        let parts = vec![bold_text];
        let line_widths = self.measure_wrapped_lines(&parts, prefix_width, prefix_width);

        self.write_wrapped_text(&parts, prefix, prefix)?;
        writeln!(self.writer)?;

        let underline_width = line_widths.into_iter().max().unwrap_or(0);
        let line = self.styled_line(self.style.heading_underlines[1], underline_width);
        writeln!(self.writer, "{prefix}{line}")
    }

    /// A horizontal line that is part of a heading or code block.
    fn styled_line(&self, character: char, width: usize) -> String {
        let line = character.to_string().repeat(width);
        self.style.line_style.apply(&line)
    }

    /// Headings from level 4 on are only bold.
    fn write_lower_header_paragraph(
        &mut self,
        spans: &[Span],
        prefix: &str,
    ) -> std::io::Result<()> {
        let (bold_text, _) = self.render_heading_text(spans)?;
        self.write_wrapped_text(&[bold_text], prefix, prefix)?;
        writeln!(self.writer)
    }

    fn write_text_paragraph(
        &mut self,
        spans: &[Span],
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        if spans.is_empty() {
            writeln!(self.writer)?;
            return Ok(());
        }

        // Build the formatted text first
        let mut text_parts = Vec::new();
        for span in spans {
            self.collect_formatted_text(span, &mut text_parts)?;
        }

        // Now write with proper wrapping
        self.write_wrapped_text(&text_parts, prefix, continuation_prefix)?;
        writeln!(self.writer)?;

        Ok(())
    }

    fn write_checklist_text(
        &mut self,
        item: &ChecklistItem,
        first_prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let mut text_parts = Vec::new();
        for span in &item.content {
            self.collect_formatted_text(span, &mut text_parts)?;
        }

        if text_parts.is_empty() {
            write!(self.writer, "{}", first_prefix)?;
        } else {
            self.write_wrapped_text(&text_parts, first_prefix, continuation_prefix)?;
        }

        Ok(())
    }

    fn apply_bold(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }

        if let Some(style_tags) = self.style.text_styles.get(&InlineStyle::Bold) {
            format!("{}{}{}", style_tags.begin, text, style_tags.end)
        } else {
            text.to_string()
        }
    }

    fn collect_formatted_text(
        &mut self,
        span: &Span,
        parts: &mut Vec<String>,
    ) -> std::io::Result<()> {
        if span.style == InlineStyle::Link {
            return self.collect_link_text(span, parts);
        }
        if footnotes::is_reference(span) {
            match self.reference_index(span) {
                Some(index) => self.push_reference_index(parts, index),
                None => self.push_text_fragment(parts, &format!("[{}]", span.text)),
            }
            return Ok(());
        }

        self.begin_style(span.style, parts);
        if !span.text.is_empty() {
            self.push_text_fragment(parts, &span.text);
        }
        for child in &span.children {
            self.collect_formatted_text(child, parts)?;
        }
        self.end_style(span.style, parts);

        Ok(())
    }

    fn begin_style(&mut self, style: InlineStyle, parts: &mut Vec<String>) {
        if let Some(tags) = self.style.text_styles.get(&style) {
            parts.push(tags.begin.clone());
        }
        self.open_styles.push(style);
    }

    fn end_style(&mut self, style: InlineStyle, parts: &mut Vec<String>) {
        self.open_styles.pop();
        let text_styles = &self.style.text_styles;
        let Some(tags) = text_styles.get(&style) else {
            return;
        };
        parts.push(tags.end.clone());
        // This has also ended the styles around it that end the same way, such as the
        // color of a link that contains code.
        let outer = self.open_styles.iter().filter_map(|s| text_styles.get(s));
        if let Some(outer) = outer.rev().find(|outer| outer.end == tags.end) {
            parts.push(outer.begin.clone());
        }
    }

    fn collect_link_text(&mut self, span: &Span, parts: &mut Vec<String>) -> std::io::Result<()> {
        let Some(target) = span.link_target.as_ref() else {
            if !span.text.is_empty() {
                self.push_text_fragment(parts, &span.text);
            }
            for child in &span.children {
                self.collect_formatted_text(child, parts)?;
            }
            return Ok(());
        };

        let hyperlink = if self.style.enable_osc8_hyperlinks {
            Some(self.next_osc8_link(target))
        } else {
            None
        };

        if !span.has_content() {
            // A bare autolink shows its own target as the link text.
            self.begin_style(InlineStyle::Link, parts);
            if let Some(link) = &hyperlink {
                parts.push(self.osc8_start(link));
            }
            self.push_text_fragment(parts, target);
            if hyperlink.is_some() {
                parts.push(self.osc8_end());
            }
            self.end_style(InlineStyle::Link, parts);
            return Ok(());
        }

        if Self::is_mailto_with_matching_description(span, target) {
            self.begin_style(InlineStyle::Link, parts);
            if let Some(link) = &hyperlink {
                parts.push(self.osc8_start(link));
            }

            if !span.text.is_empty() {
                self.push_text_fragment(parts, &span.text);
            }

            for child in &span.children {
                self.collect_formatted_text(child, parts)?;
            }

            if hyperlink.is_some() {
                parts.push(self.osc8_end());
            }
            self.end_style(InlineStyle::Link, parts);

            return Ok(());
        }

        let footnote_index = self.reference_index(span);

        self.begin_style(InlineStyle::Link, parts);
        if let Some(link) = &hyperlink {
            parts.push(self.osc8_start(link));
        }

        if !span.text.is_empty() {
            self.push_text_fragment(parts, &span.text);
        }

        for child in &span.children {
            self.collect_formatted_text(child, parts)?;
        }

        if hyperlink.is_some() {
            parts.push(self.osc8_end());
        }
        self.end_style(InlineStyle::Link, parts);

        if let Some(index) = footnote_index {
            self.push_reference_index(parts, index);
        }
        Ok(())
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
                    && !Self::is_mailto_with_matching_description(span, target) =>
            {
                Reference::Link(target.clone())
            }
            _ => return None,
        };
        Some(self.references.index_of(reference))
    }

    fn push_reference_index(&self, parts: &mut Vec<String>, index: usize) {
        // Two superscript numbers in a row would look like a single one.
        let previous = parts.iter().rev().find(|part| !part.starts_with('\x1b'));
        let is_superscript = |ch: char| SUPERSCRIPTS.contains(&ch);
        if self.style.link_index_format == LinkIndexFormat::SuperscriptArabic
            && previous.is_some_and(|part| part.ends_with(is_superscript))
        {
            parts.push(",".to_string());
        }
        parts.push(self.format_link_index(index));
    }

    fn is_mailto_with_matching_description(span: &Span, target: &str) -> bool {
        let Some(address) = target.strip_prefix("mailto:") else {
            return false;
        };

        let mut description = String::new();
        Self::collect_visible_text(span, &mut description);

        if description.is_empty() {
            return false;
        }

        description.trim() == address.trim()
    }

    fn collect_visible_text(span: &Span, buffer: &mut String) {
        if !span.text.is_empty() {
            buffer.push_str(&span.text);
        }

        for child in &span.children {
            Self::collect_visible_text(child, buffer);
        }
    }

    /// Queues document text for output, splitting it at hard line breaks.
    ///
    /// Every visible run of document text passes through here, which makes this
    /// the place to neutralize characters the terminal would otherwise act on
    /// (see [`printable`]). Callers must pass *raw* document text for that reason
    /// — never a string already wrapped in escape sequences.
    fn push_text_fragment(&self, parts: &mut Vec<String>, text: &str) {
        if text.is_empty() {
            return;
        }

        let text = printable(text);
        let text = text.as_ref();

        if text.contains('\n') {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    parts.push("\n".to_string());
                }
                if !line.is_empty() {
                    parts.push(line.to_string());
                }
            }
        } else {
            parts.push(text.to_string());
        }
    }

    fn next_osc8_link(&mut self, target: &str) -> Osc8Link {
        let id = self.next_hyperlink_id.to_string();
        self.next_hyperlink_id += 1;
        Osc8Link::new(Some(id), target.to_string())
    }

    fn osc8_start(&self, link: &Osc8Link) -> String {
        let params = link
            .id
            .as_ref()
            .map(|id| format!("id={}", id))
            .unwrap_or_default();
        // A target carrying `\x07` or `\x1b\\` would end the sequence early and
        // hand the rest of itself to the terminal as commands.
        format!("\x1b]8;{};{}\x1b\\", params, printable(&link.target))
    }

    fn osc8_end(&self) -> String {
        "\x1b]8;;\x1b\\".to_string()
    }

    fn osc8_wrap(&self, link: &Osc8Link, text: &str) -> String {
        if self.style.enable_osc8_hyperlinks {
            format!("{}{}{}", self.osc8_start(link), text, self.osc8_end())
        } else {
            text.to_string()
        }
    }

    fn link_label(&self, index: usize, max_width: usize) -> String {
        let mut label = self.format_link_index(index);
        while label.chars().count() < max_width {
            label.insert(0, ' ');
        }
        label.push(' ');
        label
    }

    fn format_link_index(&self, index: usize) -> String {
        match self.style.link_index_format {
            LinkIndexFormat::SuperscriptArabic => self.superscript_number(index),
            LinkIndexFormat::Bracketed => format!("[{}]", index),
        }
    }

    fn superscript_number(&self, index: usize) -> String {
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

    fn write_wrapped_text(
        &mut self,
        parts: &[String],
        prefix: &str,
        continuation_prefix: &str,
    ) -> std::io::Result<()> {
        let mut full_text = String::new();
        let mut has_forced_breaks = false;

        for part in parts {
            if part == "\n" {
                has_forced_breaks = true;
                full_text.push('\n');
            } else {
                full_text.push_str(part);
            }
        }

        let mut active_styles: Vec<InlineStyle> = Vec::new();
        let mut active_osc_links: Vec<Osc8Link> = Vec::new();

        if has_forced_breaks {
            let lines: Vec<&str> = full_text.split('\n').collect();
            for (i, line) in lines.iter().enumerate() {
                if i == 0 {
                    write!(self.writer, "{}", prefix)?;
                    self.write_wrapped_line(
                        line,
                        self.visible_width(prefix),
                        continuation_prefix,
                        &mut active_styles,
                        &mut active_osc_links,
                    )?;
                } else {
                    self.write_line_break(continuation_prefix, &active_styles, &active_osc_links)?;
                    self.write_wrapped_line(
                        line,
                        self.visible_width(continuation_prefix),
                        continuation_prefix,
                        &mut active_styles,
                        &mut active_osc_links,
                    )?;
                }
            }
        } else {
            write!(self.writer, "{}", prefix)?;
            self.write_wrapped_line(
                &full_text,
                self.visible_width(prefix),
                continuation_prefix,
                &mut active_styles,
                &mut active_osc_links,
            )?;
        }

        Ok(())
    }

    fn measure_wrapped_lines(
        &self,
        parts: &[String],
        initial_prefix_width: usize,
        continuation_prefix_width: usize,
    ) -> Vec<usize> {
        let mut full_text = String::new();
        let mut has_forced_breaks = false;

        for part in parts {
            if part == "\n" {
                has_forced_breaks = true;
                full_text.push('\n');
            } else {
                full_text.push_str(part);
            }
        }

        if full_text.is_empty() {
            return Vec::new();
        }

        let mut widths = Vec::new();

        if has_forced_breaks {
            for (idx, segment) in full_text.split('\n').enumerate() {
                let prefix_width = if idx == 0 {
                    initial_prefix_width
                } else {
                    continuation_prefix_width
                };
                self.measure_wrapped_segment(
                    segment,
                    prefix_width,
                    continuation_prefix_width,
                    &mut widths,
                );
            }
        } else {
            self.measure_wrapped_segment(
                &full_text,
                initial_prefix_width,
                continuation_prefix_width,
                &mut widths,
            );
        }

        widths
    }

    fn measure_wrapped_segment(
        &self,
        text: &str,
        initial_prefix_width: usize,
        continuation_prefix_width: usize,
        widths: &mut Vec<usize>,
    ) {
        if text.is_empty() {
            return;
        }

        let (leading_spaces, trimmed_text) = split_indentation(text);

        let mut current_width = 0usize;
        let mut line_width = initial_prefix_width;
        let mut pending_whitespace = 0usize;
        let mut saw_visible_token = false;

        for _ in 0..leading_spaces {
            current_width += 1;
            line_width += 1;
            saw_visible_token = true;
        }

        if trimmed_text.is_empty() {
            if current_width > 0 {
                widths.push(current_width);
            }
            return;
        }

        let tokens = self.tokenize_for_wrap(trimmed_text);

        if tokens.is_empty() {
            if current_width > 0 {
                widths.push(current_width);
            }
            return;
        }

        for (is_whitespace, token) in tokens {
            if is_whitespace {
                pending_whitespace += token.chars().count();
                continue;
            }

            let word_width = self.visible_width(&token);
            let whitespace_width = if current_width == 0 {
                0
            } else {
                pending_whitespace
            };

            if line_width + whitespace_width + word_width > self.style.wrap_width
                && current_width > 0
            {
                widths.push(current_width);
                line_width = continuation_prefix_width;
                current_width = 0;
                pending_whitespace = 0;
            }

            if pending_whitespace > 0 && current_width > 0 {
                line_width += pending_whitespace;
                current_width += pending_whitespace;
            }
            pending_whitespace = 0;

            current_width += word_width;
            line_width += word_width;
            if word_width > 0 {
                saw_visible_token = true;
            }
        }

        if current_width > 0 || saw_visible_token {
            widths.push(current_width);
        }
    }

    fn tokenize_for_wrap(&self, text: &str) -> Vec<(bool, String)> {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut current_kind: Option<bool> = None;

        for ch in text.chars() {
            let is_whitespace = ch.is_whitespace();
            match current_kind {
                Some(kind) if kind == is_whitespace => current.push(ch),
                Some(kind) => {
                    tokens.push((kind, std::mem::take(&mut current)));
                    current.push(ch);
                    current_kind = Some(is_whitespace);
                }
                None => {
                    current.push(ch);
                    current_kind = Some(is_whitespace);
                }
            }
        }

        if let Some(kind) = current_kind {
            tokens.push((kind, current));
        }

        tokens
    }

    fn write_wrapped_line(
        &mut self,
        text: &str,
        initial_width: usize,
        continuation_prefix: &str,
        active_styles: &mut Vec<InlineStyle>,
        active_osc_links: &mut Vec<Osc8Link>,
    ) -> std::io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }

        let (leading_spaces, trimmed_text) = split_indentation(text);
        let mut current_line = String::new();
        let mut line_width = initial_width;

        if trimmed_text.is_empty() {
            return Ok(());
        }

        for _ in 0..leading_spaces {
            current_line.push(' ');
            line_width += 1;
        }

        let tokens = self.tokenize_for_wrap(trimmed_text);

        if tokens.is_empty() {
            if !current_line.is_empty() {
                write!(self.writer, "{}", current_line)?;
            }
            return Ok(());
        }

        let mut pending_whitespace = String::new();

        for (is_whitespace, token) in tokens {
            if is_whitespace {
                pending_whitespace.push_str(&token);
                continue;
            }

            let word_width = self.visible_width(&token);
            let whitespace_width = if current_line.is_empty() {
                0
            } else {
                pending_whitespace.chars().count()
            };

            if line_width + whitespace_width + word_width > self.style.wrap_width
                && !current_line.is_empty()
            {
                let trimmed_line = current_line.trim_end();
                write!(self.writer, "{}", trimmed_line)?;
                self.write_line_break(continuation_prefix, active_styles, active_osc_links)?;
                line_width = self.visible_width(continuation_prefix);
                current_line.clear();
                pending_whitespace.clear();
            }

            if !pending_whitespace.is_empty() && !current_line.is_empty() {
                line_width += whitespace_width;
                current_line.push_str(&pending_whitespace);
            }
            pending_whitespace.clear();

            current_line.push_str(&token);
            line_width += word_width;
            self.update_active_styles_from_text(&token, active_styles);
            self.update_active_osc_links_from_text(&token, active_osc_links);
        }

        if !current_line.is_empty() {
            let trimmed_line = current_line.trim_end();
            write!(self.writer, "{}", trimmed_line)?;
        }

        Ok(())
    }

    fn write_line_break(
        &mut self,
        continuation_prefix: &str,
        active_styles: &[InlineStyle],
        active_osc_links: &[Osc8Link],
    ) -> std::io::Result<()> {
        self.write_style_resets(active_styles)?;
        self.write_osc8_resets(active_osc_links)?;
        writeln!(self.writer)?;
        write!(self.writer, "{}", continuation_prefix)?;
        self.reapply_osc8_links(active_osc_links)?;
        self.reapply_active_styles(active_styles)?;
        Ok(())
    }

    fn write_style_resets(&mut self, active_styles: &[InlineStyle]) -> std::io::Result<()> {
        for style in active_styles.iter().rev() {
            if let Some(tags) = self.style.text_styles.get(style) {
                write!(self.writer, "{}", tags.end)?;
            }
        }
        Ok(())
    }

    fn write_osc8_resets(&mut self, active_osc_links: &[Osc8Link]) -> std::io::Result<()> {
        if self.style.enable_osc8_hyperlinks {
            for _ in active_osc_links.iter().rev() {
                write!(self.writer, "{}", self.osc8_end())?;
            }
        }
        Ok(())
    }

    fn reapply_active_styles(&mut self, active_styles: &[InlineStyle]) -> std::io::Result<()> {
        for style in active_styles {
            if let Some(tags) = self.style.text_styles.get(style) {
                write!(self.writer, "{}", tags.begin)?;
            }
        }
        Ok(())
    }

    fn reapply_osc8_links(&mut self, active_osc_links: &[Osc8Link]) -> std::io::Result<()> {
        if self.style.enable_osc8_hyperlinks {
            for link in active_osc_links {
                write!(self.writer, "{}", self.osc8_start(link))?;
            }
        }
        Ok(())
    }

    fn update_active_styles_from_text(&self, text: &str, active_styles: &mut Vec<InlineStyle>) {
        for capture in ANSI_ESCAPE_REGEX.find_iter(text) {
            let sequence = capture.as_str();
            if let Some(style) = self.find_style_start(sequence) {
                active_styles.push(style);
            } else {
                // Different styles can end the same way, such as those with a color.
                active_styles.retain(|style| {
                    let tags = self.style.text_styles.get(style);
                    !tags.is_some_and(|tags| tags.end == sequence)
                });
            }
        }
    }

    fn update_active_osc_links_from_text(&self, text: &str, active_osc_links: &mut Vec<Osc8Link>) {
        if !self.style.enable_osc8_hyperlinks {
            return;
        }

        for capture in OSC8_SEQUENCE_REGEX.captures_iter(text) {
            let params = capture.get(1).map(|m| m.as_str()).unwrap_or("");
            let target = capture.get(2).map(|m| m.as_str()).unwrap_or("");
            if target.is_empty() {
                let _ = active_osc_links.pop();
            } else {
                let id = params
                    .split(':')
                    .find_map(|param| param.strip_prefix("id="))
                    .map(|value| value.to_string());
                active_osc_links.push(Osc8Link::new(id, target.to_string()));
            }
        }
    }

    fn find_style_start(&self, sequence: &str) -> Option<InlineStyle> {
        self.style.text_styles.iter().find_map(|(style, tags)| {
            if tags.begin == sequence {
                Some(*style)
            } else {
                None
            }
        })
    }

    fn visible_width(&self, text: &str) -> usize {
        // Remove ANSI escape sequences for width calculation
        let without_ansi = ANSI_ESCAPE_REGEX.replace_all(text, "");
        let visible_text = OSC8_ESCAPE_REGEX.replace_all(&without_ansi, "");
        UnicodeWidthStr::width(visible_text.as_ref())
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
fn allocate_table_widths(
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
fn proportional_split(amount: usize, weights: &[usize]) -> Vec<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ftml::parse;
    use crate::test_helpers::*;
    use crate::{TableCell, TableRow};
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    #[test]
    fn non_breaking_spaces_indent_a_line() {
        let render = |html: &str, width: usize| {
            let document = crate::html::parse(Cursor::new(html)).unwrap();
            let mut output = Vec::new();
            let mut formatter = Formatter::new_ascii(&mut output);
            formatter.style.wrap_width = width;
            formatter.write_document(&document).unwrap();
            String::from_utf8(output).unwrap()
        };
        assert_eq!(
            render("<p>&nbsp; a<br>\n&nbsp;&nbsp;&nbsp; b<br>c</p>", 80),
            "  a\n    b\nc\n"
        );
        // Text still fits if there are more of them than there is room for.
        let spaces = "&nbsp;".repeat(30);
        assert_eq!(render(&format!("<p>{spaces}a b</p>"), 20), "\na b\n");
        assert_eq!(render("<p>a&nbsp;b&nbsp;c</p>", 3), "a\u{a0}b\nc\n");
    }

    // ----- Non-printable characters in document text -----------------------

    /// Every control character in `rendered`, ignoring line breaks and the escape
    /// sequences the formatter itself emits for styling and hyperlinks.
    fn stray_control_chars(rendered: &str) -> Vec<char> {
        let without_osc8 = OSC8_ESCAPE_REGEX.replace_all(rendered, "");
        let without_ansi = ANSI_ESCAPE_REGEX.replace_all(&without_osc8, "");
        without_ansi
            .chars()
            .filter(|ch| ch.is_control() && *ch != '\n')
            .collect()
    }

    #[test]
    fn control_characters_in_text_are_shown_not_executed() {
        let rendered = render_doc(
            doc(vec![p__("red\u{1b}[31m alert and Depl\u{1b}oyment")]),
            FormattingStyle::ascii(),
        );
        assert!(
            rendered.contains("red␛[31m alert and Depl␛oyment"),
            "{rendered:?}"
        );
        assert_eq!(stray_control_chars(&rendered), Vec::<char>::new());
    }

    #[test]
    fn control_characters_in_code_blocks_are_shown_not_executed() {
        let rendered = render_doc(
            doc(vec![code_block__("clear\u{1b}[2J\tindented")]),
            FormattingStyle::ascii(),
        );
        assert!(rendered.contains("clear␛[2J\tindented"), "{rendered:?}");
        // The tab is real layout whitespace and stays as it is.
        assert_eq!(stray_control_chars(&rendered), vec!['\t']);
    }

    #[test]
    fn a_link_target_cannot_break_out_of_the_osc8_sequence() {
        // `\x07` and `\x1b\\` both terminate an OSC 8 sequence: a target carrying
        // one would hand the remainder of itself to the terminal as commands.
        let rendered = render_doc(
            doc(vec![p_(vec![link__("https://x/\u{7}\u{1b}[31m")])]),
            FormattingStyle::ansi(),
        );
        assert!(rendered.contains("https://x/␇␛[31m"), "{rendered:?}");
        assert_eq!(stray_control_chars(&rendered), Vec::<char>::new());
        // One complete hyperlink, opened and closed exactly once.
        assert_eq!(rendered.matches("\u{1b}]8;").count(), 2, "{rendered:?}");
    }

    #[test]
    fn a_substituted_character_still_occupies_one_column() {
        // The wrapper (and the pager) read an ESC as the start of a zero-width
        // escape sequence and swallow what follows it; the stand-in measures like
        // any other single-cell glyph, so the layout stays honest.
        let rendered = render_doc(doc(vec![p__("a\u{1b}bc")]), FormattingStyle::ascii());
        let line = rendered.lines().find(|l| !l.trim().is_empty()).unwrap();
        assert_eq!(visible_line_width(line), 4, "{line:?}");
    }

    // ----- Width-aware table rendering -------------------------------------

    fn th(s: &str) -> TableCell {
        TableCell::new_header().with_content(vec![Span::new_text(s)])
    }
    fn td(s: &str) -> TableCell {
        TableCell::new_data().with_content(vec![Span::new_text(s)])
    }
    fn td_spans(content: Vec<Span>) -> TableCell {
        TableCell::new_data().with_content(content)
    }
    fn trow(cells: Vec<TableCell>) -> TableRow {
        TableRow::new().with_cells(cells)
    }

    fn render_table_ascii(rows: Vec<TableRow>, width: usize) -> String {
        let mut style = FormattingStyle::ascii();
        style.wrap_width = width;
        render_doc(doc(vec![Paragraph::new_table().with_rows(rows)]), style)
    }

    fn render_doc(document: Document, style: FormattingStyle) -> String {
        let mut output = Vec::new();
        Formatter::new(&mut output, style)
            .write_document(&document)
            .unwrap();
        String::from_utf8(output).unwrap()
    }

    /// Visible width of a line, ignoring ANSI/OSC8 escape sequences.
    fn visible_line_width(line: &str) -> usize {
        let without_ansi = ANSI_ESCAPE_REGEX.replace_all(line, "");
        let visible = OSC8_ESCAPE_REGEX.replace_all(&without_ansi, "");
        UnicodeWidthStr::width(visible.as_ref())
    }

    /// Returns the non-empty content lines of a rendered table, ignoring any
    /// trailing style-reset line emitted by the ANSI formatter.
    fn table_lines(rendered: &str) -> Vec<&str> {
        rendered
            .lines()
            .filter(|line| visible_line_width(line) > 0)
            .collect()
    }

    /// Asserts the rendered grid is rectangular (all lines share one visible
    /// width), that width never exceeds `max_width`, and that border rows match
    /// the `+---+` shape.
    fn assert_well_formed(rendered: &str, max_width: usize) {
        let lines = table_lines(rendered);
        assert!(!lines.is_empty(), "expected a rendered table");
        let grid_width = visible_line_width(lines[0]);
        for line in &lines {
            assert_eq!(
                visible_line_width(line),
                grid_width,
                "line {line:?} is not aligned with the rest of the grid"
            );
        }
        assert!(
            grid_width <= max_width,
            "table width {grid_width} exceeds available width {max_width}"
        );
        // Glyphs that may appear in a horizontal rule row, across both the
        // ASCII and box-drawing border presets.
        const RULE_GLYPHS: &[char] = &['+', '-', '─', '┌', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘'];
        const RULE_STARTS: &[char] = &['+', '┌', '├', '└'];
        for line in &lines {
            let stripped = ANSI_ESCAPE_REGEX.replace_all(line, "");
            if stripped.starts_with(RULE_STARTS) {
                assert!(
                    stripped.chars().all(|c| RULE_GLYPHS.contains(&c)),
                    "malformed border row {line:?}"
                );
            }
        }
    }

    #[test]
    fn table_fits_naturally_when_within_width() {
        // A small table comfortably inside the available width is laid out at
        // its natural column widths with no wrapping.
        let rendered = render_table_ascii(
            vec![
                trow(vec![th("Name"), th("Age")]),
                trow(vec![td("Alice"), td("30")]),
            ],
            72,
        );
        let expected = "+-------+-----+\n\
                        | Name  | Age |\n\
                        +-------+-----+\n\
                        | Alice | 30  |\n\
                        +-------+-----+\n";
        assert_eq!(rendered, expected);
    }

    #[test]
    fn table_uses_box_drawing_borders_in_ansi() {
        // Terminal output draws the grid with Unicode box-drawing characters,
        // with proper corners and junctions rather than a uniform `+`.
        let mut style = FormattingStyle::ansi();
        style.wrap_width = 72;
        let rendered = render_doc(
            doc(vec![Paragraph::new_table().with_rows(vec![
                trow(vec![th("Name"), th("Age")]),
                trow(vec![td("Alice"), td("30")]),
            ])]),
            style,
        );
        let stripped = ANSI_ESCAPE_REGEX.replace_all(&rendered, "");
        let expected = "┌───────┬─────┐\n\
                        │ Name  │ Age │\n\
                        ├───────┼─────┤\n\
                        │ Alice │ 30  │\n\
                        └───────┴─────┘\n";
        assert_eq!(stripped, expected);
        // The portable ASCII characters must not leak into terminal output.
        assert!(!stripped.contains('+'));
        assert!(!stripped.contains('|'));
    }

    #[test]
    fn table_wraps_wide_column_to_available_width() {
        let rendered = render_table_ascii(
            vec![
                trow(vec![th("ID"), th("Description")]),
                trow(vec![
                    td("1"),
                    td("The quick brown fox jumps over the lazy dog repeatedly"),
                ]),
            ],
            30,
        );
        let expected = "+----+-----------------------+\n\
                        | ID | Description           |\n\
                        +----+-----------------------+\n\
                        | 1  | The quick brown fox   |\n\
                        |    | jumps over the lazy   |\n\
                        |    | dog repeatedly        |\n\
                        +----+-----------------------+\n";
        assert_eq!(rendered, expected);
        assert_well_formed(&rendered, 30);
    }

    #[test]
    fn table_keeps_narrow_columns_compact() {
        // The wide column should absorb the squeeze; the narrow "ID" column
        // stays at its natural two-character width.
        let rendered = render_table_ascii(
            vec![
                trow(vec![th("ID"), th("Description")]),
                trow(vec![
                    td("1"),
                    td("The quick brown fox jumps over the lazy dog repeatedly"),
                ]),
            ],
            30,
        );
        for line in table_lines(&rendered) {
            // "+----+" => ID column content width is 2.
            assert!(line.starts_with("+----+") || line.starts_with("| "));
        }
        assert!(rendered.contains("| ID |"));
        assert!(rendered.contains("| 1  |"));
    }

    #[test]
    fn table_distributes_slack_between_two_wide_columns() {
        // Both columns are too wide to keep at natural size, so both wrap and
        // the table still fits.
        let rendered = render_table_ascii(
            vec![
                trow(vec![th("Pros"), th("Cons")]),
                trow(vec![
                    td("Cheaper to operate and faster to deploy across regions"),
                    td("Requires substantial up-front engineering investment now"),
                ]),
            ],
            50,
        );
        assert_well_formed(&rendered, 50);
        let lines = table_lines(&rendered);
        // Each wide column must have wrapped onto multiple physical lines.
        let body_lines = lines
            .iter()
            .filter(|l| l.starts_with("| ") && !l.contains("Pros"))
            .count();
        assert!(
            body_lines >= 2,
            "expected the body row to wrap across multiple lines, got {body_lines}"
        );
    }

    #[test]
    fn table_hard_breaks_word_longer_than_column() {
        // When even the longest word cannot fit the squeezed column, the word
        // is hard-broken rather than overflowing the grid.
        let rendered = render_table_ascii(
            vec![
                trow(vec![th("Key"), th("Value")]),
                trow(vec![td("url"), td("https://example.com/very/long/path")]),
            ],
            16,
        );
        let expected = "+---+----------+\n\
                        | K | Value    |\n\
                        | e |          |\n\
                        | y |          |\n\
                        +---+----------+\n\
                        | u | https:// |\n\
                        | r | example. |\n\
                        | l | com/very |\n\
                        |   | /long/pa |\n\
                        |   | th       |\n\
                        +---+----------+\n";
        assert_eq!(rendered, expected);
        assert_well_formed(&rendered, 16);
    }

    #[test]
    fn table_never_exceeds_available_width_across_widths() {
        // The core requirement: whatever the terminal width, the table fits.
        let rows = || {
            vec![
                trow(vec![th("Region"), th("Notes")]),
                trow(vec![
                    td("eu-central"),
                    td("Frankfurt data centre with full sovereignty guarantees and redundant power"),
                ]),
                trow(vec![
                    td("eu-west"),
                    td("Dublin region, lower latency for western Europe but fewer availability zones"),
                ]),
            ]
        };
        for width in [20usize, 24, 30, 40, 60, 72, 80, 100, 120] {
            let rendered = render_table_ascii(rows(), width);
            assert_well_formed(&rendered, width);
        }
    }

    #[test]
    fn realistic_four_column_table_wraps_cleanly() {
        // Mirrors the shape of real specs: a few narrow columns plus one
        // dominant free-text column. At a typical terminal width the long
        // words still fit, so nothing is hard-broken.
        let rows = vec![
            trow(vec![
                th("Requirement"),
                th("Owner"),
                th("Status"),
                th("Details"),
            ]),
            trow(vec![
                td("Data residency"),
                td("Platform"),
                td("Done"),
                td("All customer data is stored exclusively within the European Union and never replicated elsewhere"),
            ]),
            trow(vec![
                td("Audit logging"),
                td("Security"),
                td("Planned"),
                td("Immutable audit trails retained for seven years to satisfy regulatory obligations"),
            ]),
        ];
        let rendered = render_table_ascii(rows, 100);
        assert_well_formed(&rendered, 100);
        // Long words are preserved intact (no hard-break at this width).
        assert!(rendered.contains("exclusively"));
        assert!(rendered.contains("regulatory"));
        // The Details column wrapped onto multiple lines.
        assert!(rendered.matches("European").count() <= 1);
        let detail_lines = table_lines(&rendered)
            .iter()
            .filter(|l| l.contains("Done") || l.starts_with("| "))
            .count();
        assert!(detail_lines > 4, "expected wrapped detail rows");
    }

    #[test]
    fn table_bold_header_survives_wrapping_in_ansi() {
        let mut style = FormattingStyle::ansi();
        style.wrap_width = 24;
        let rendered = render_doc(
            doc(vec![Paragraph::new_table().with_rows(vec![
                trow(vec![th("Key"), th("Long header that wraps")]),
                trow(vec![td("a"), td("value")]),
            ])]),
            style,
        );
        assert_well_formed(&rendered, 24);
        // The header cell wrapped, and bold is re-opened on the continuation
        // line so styling does not leak or drop across the break.
        let bold_open = "\x1b[1m";
        let bold_close = "\x1b[22m";
        assert!(rendered.matches(bold_open).count() >= 3);
        assert!(rendered.matches(bold_close).count() >= 3);
    }

    #[test]
    fn table_preserves_inline_style_across_wrap_in_ansi() {
        let mut style = FormattingStyle::ansi();
        style.wrap_width = 28;
        let rendered = render_doc(
            doc(vec![Paragraph::new_table().with_rows(vec![
                trow(vec![th("Term"), th("Definition")]),
                trow(vec![
                    td("SLA"),
                    td_spans(vec![
                        span("A "),
                        b__("strongly binding"),
                        span(" service level agreement"),
                    ]),
                ]),
            ])]),
            style,
        );
        assert_well_formed(&rendered, 28);
        // Bold tags remain balanced even though the cell wraps.
        assert_eq!(
            rendered.matches("\x1b[1m").count(),
            rendered.matches("\x1b[22m").count()
        );
    }

    #[test]
    fn nested_table_respects_reduced_width() {
        // A table inside a blockquote is indented by the quote prefix; the grid
        // must still fit within the overall wrap width.
        let table = Paragraph::new_table().with_rows(vec![
            trow(vec![th("Item"), th("Description")]),
            trow(vec![
                td("Widget"),
                td("A small but surprisingly verbose description that must wrap"),
            ]),
        ]);
        let mut style = FormattingStyle::ascii();
        style.wrap_width = 40;
        let rendered = render_doc(doc(vec![quote_(vec![table])]), style);
        for line in table_lines(&rendered) {
            assert!(
                visible_line_width(line) <= 40,
                "nested table line exceeds width: {line:?}"
            );
            assert!(line.starts_with("| "), "expected quote prefix on {line:?}");
        }
    }

    #[test]
    fn allocate_returns_natural_widths_when_table_fits() {
        assert_eq!(
            allocate_table_widths(&[2, 5, 3], &[2, 3, 3], 20),
            vec![2, 5, 3]
        );
    }

    #[test]
    fn allocate_shrinks_wide_column_proportionally() {
        // Narrow column keeps its width; the wide column absorbs the rest.
        assert_eq!(allocate_table_widths(&[2, 54], &[2, 10], 23), vec![2, 21]);
    }

    #[test]
    fn allocate_falls_back_when_minimums_do_not_fit() {
        let widths = allocate_table_widths(&[1, 100], &[1, 100], 5);
        assert_eq!(widths, vec![1, 4]);
        assert!(widths.iter().all(|&w| w >= 1));
        assert!(widths.iter().sum::<usize>() <= 5);
    }

    #[test]
    fn proportional_split_sums_to_amount() {
        assert_eq!(proportional_split(11, &[0, 44]), vec![0, 11]);
        let three = proportional_split(10, &[1, 1, 1]);
        assert_eq!(three.iter().sum::<usize>(), 10);
        // Zero weights spread the amount as evenly as possible.
        assert_eq!(proportional_split(5, &[0, 0]), vec![3, 2]);
    }

    #[test]
    fn test_ascii_formatting() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![p_(vec![span("Hello "), b__("world"), span("!")])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        println!("ASCII format result: '{}'", result);

        // ASCII formatter should not add any styling
        assert!(result.contains("Hello world!"));
        assert!(!result.contains("\x1b["));
    }

    #[test]
    fn test_ansi_formatting() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![p_(vec![span("Hello "), b__("world"), span("!")])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        // ANSI formatter should add bold styling
        assert!(result.contains("\x1b[1m")); // Bold begin
        assert!(result.contains("\x1b[22m")); // Bold end
        assert!(result.contains("\x1b[0m")); // Reset at end
    }

    #[test]
    fn test_ascii_and_ansi_preserve_consecutive_spaces() {
        let doc = doc(vec![p_(vec![span("A   B")])]);

        let mut ascii_output = Vec::new();
        Formatter::new_ascii(&mut ascii_output)
            .write_document(&doc)
            .unwrap();
        let ascii_result = String::from_utf8(ascii_output).unwrap();
        assert_eq!(ascii_result, "A   B\n");

        let mut ansi_output = Vec::new();
        Formatter::new_ansi(&mut ansi_output)
            .write_document(&doc)
            .unwrap();
        let ansi_result = String::from_utf8(ansi_output).unwrap();
        assert_eq!(ansi_result, "A   B\n\x1b[0m");
    }

    #[test]
    fn test_horizontal_rule_ascii_centered_with_spacing() {
        let document = doc(vec![p__("A"), Paragraph::new_horizontal_rule(), p__("B")]);
        let result = render_doc(document, FormattingStyle::ascii());

        // Plain ASCII output must not carry any escape sequences.
        assert!(!result.contains('\x1b'));

        // Ten Unicode line characters around a spaced, centered bullet,
        // centered within the default 72-column width (padding = (72-13)/2).
        let rule_line = format!("{}───── • ─────", " ".repeat(29));
        // Two blank lines above and below the rule.
        assert_eq!(result, format!("A\n\n\n{rule_line}\n\n\nB\n"));
    }

    #[test]
    fn test_horizontal_rule_ansi_is_dim() {
        let document = doc(vec![p__("A"), Paragraph::new_horizontal_rule(), p__("B")]);
        let result = render_doc(document, FormattingStyle::ansi());

        // The rule glyphs are wrapped in the dim on/off SGR pair.
        assert!(
            result.contains("\x1b[2m───── • ─────\x1b[22m"),
            "expected a dim rule, got: {result:?}"
        );
    }

    #[test]
    fn test_definition_list_ascii_indents_descriptions() {
        let document = doc(vec![dl_(vec![
            di_(
                vec![spans("Apple")],
                vec![p__("Pomaceous fruit"), p__("An American company")],
            ),
            di_(vec![spans("Orange")], vec![p__("Citrus fruit")]),
        ])]);
        let result = render_doc(document, FormattingStyle::ascii());

        // Terms sit at the margin (bold carries no ASCII escapes, so they render
        // plain); the definition is indented beneath, with the usual blank line
        // between its paragraphs (carrying the indent, as list items do), and a
        // blank line separates the two groups.
        assert_eq!(
            result,
            "Apple\n    Pomaceous fruit\n    \n    An American company\n\n\
             Orange\n    Citrus fruit\n"
        );
    }

    #[test]
    fn test_definition_list_ansi_term_is_bold() {
        let document = doc(vec![dl_(vec![di_(
            vec![spans("Apple")],
            vec![p__("Pomaceous fruit")],
        )])]);
        let result = render_doc(document, FormattingStyle::ansi());

        // The term is wrapped in the bold on/off SGR pair; the definition is not.
        assert!(
            result.contains("\x1b[1mApple\x1b[22m"),
            "expected a bold term, got: {result:?}"
        );
        assert!(
            !result.contains("\x1b[1mPomaceous"),
            "definition text must not be bold, got: {result:?}"
        );
    }

    #[test]
    fn test_ansi_wrapped_style_does_not_color_prefix() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);
        formatter.style.wrap_width = 20;

        let doc = doc(vec![ul_(vec![li_(vec![p_(vec![mark__(
            "Highlighted content that wraps to another line.",
        )])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(
            result.contains("\x1b[27m\n   \x1b[7m"),
            "Expected highlight styling to reset before the newline and resume after the indent"
        );
    }

    #[test]
    fn test_ansi_forced_newline_reapplies_after_prefix() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![quote_(vec![p_(vec![mark__(
            "Styled first line\nstyled second line continues.",
        )])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(
            result.contains("\x1b[27m\n\x1b[2;37m▌ \x1b[22;39m\x1b[7m"),
            "Expected quote prefix to keep its own style around forced line breaks"
        );
    }

    #[test]
    fn test_ascii_links_with_footnotes() {
        let doc = doc(vec![
            p_(vec![
                span("Visit "),
                link_text__("https://example.com/docs", "Docs"),
                span(" and "),
                link__("https://example.com/plain"),
                span("."),
            ]),
            h2_("Next section"),
        ]);

        let mut output = Vec::new();
        Formatter::new_ascii(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("Docs¹"));
        assert!(result.contains("¹ https://example.com/docs"));
        assert!(result.contains("https://example.com/plain"));
        assert!(!result.contains("https://example.com/plain¹"));

        let footnote_pos = result.find("¹ https://example.com/docs").unwrap();
        let heading_pos = result.find("Next section").unwrap();
        assert!(footnote_pos < heading_pos);
        let footnote_entry = "¹ https://example.com/docs";
        let footer_start = result.find(footnote_entry).unwrap();
        let after_entry = footer_start + footnote_entry.len();
        assert!(
            result[after_entry..].starts_with('\n'),
            "expected newline after footnote entry"
        );
    }

    #[test]
    fn test_ansi_links_with_footnotes() {
        let doc = doc(vec![
            p_(vec![
                span("Visit "),
                link_text__("https://example.com/docs", "Docs"),
                span(" and "),
                link__("https://example.com/plain"),
                span("."),
            ]),
            h2_("Next section"),
        ]);

        let mut output = Vec::new();
        Formatter::new_ansi(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b]8;id=1;https://example.com/docs\x1b\\Docs"));
        let docs_pos = result.find("Docs").unwrap();
        let index_marker = "\x1b]8;;\x1b\\\x1b[39m¹";
        let index_pos = result
            .find(index_marker)
            .expect("superscript index marker missing");
        assert!(docs_pos < index_pos);
        assert!(result.contains(
            "\x1b]8;id=2;https://example.com/plain\x1b\\https://example.com/plain\x1b]8;;\x1b\\"
        ));
        assert!(result.contains(
            "¹ \x1b[94m\x1b]8;id=3;https://example.com/docs\x1b\\https://example.com/docs\x1b]8;;\x1b\\"
        ));
        assert!(result.ends_with("\x1b[0m"));
    }

    #[test]
    fn test_ansi_links_without_footnotes_when_disabled() {
        let doc = doc(vec![
            p_(vec![
                span("Visit "),
                link_text__("https://example.com/docs", "Docs"),
                span(" and "),
                link__("https://example.com/plain"),
                span("."),
            ]),
            h2_("Next section"),
        ]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ansi();
        style.link_footnotes = false;
        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b]8;id=1;https://example.com/docs\x1b\\Docs"));
        assert!(
            result.contains("\x1b]8;id=2;https://example.com/plain\x1b\\https://example.com/plain")
        );
        assert!(result.contains("Next section"));
        assert!(!result.contains("\x1b]8;;\x1b\\\x1b[39m¹"));
        assert!(!result.contains("\n¹ "));
        assert!(result.ends_with("\x1b[0m"));
    }

    #[test]
    fn test_duplicate_links_share_indices() {
        let doc = doc(vec![p_(vec![
            span("See "),
            link_text__("https://example.com/docs", "Docs"),
            span(" and later revisit "),
            link_text__("https://example.com/docs", "Docs again"),
            span(" for details."),
        ])]);

        let mut ascii_output = Vec::new();
        Formatter::new_ascii(&mut ascii_output)
            .write_document(&doc)
            .unwrap();
        let ascii_result = String::from_utf8(ascii_output).unwrap();
        assert!(ascii_result.contains("Docs¹"));
        assert!(ascii_result.contains("Docs again¹"));
        assert_eq!(ascii_result.matches("\n¹ ").count(), 1);
        assert!(!ascii_result.contains('²'));

        let mut ansi_output = Vec::new();
        Formatter::new_ansi(&mut ansi_output)
            .write_document(&doc)
            .unwrap();
        let ansi_result = String::from_utf8(ansi_output).unwrap();
        assert!(ansi_result.contains("Docs\x1b]8;;\x1b\\\x1b[39m¹"));
        assert!(ansi_result.contains("Docs again\x1b]8;;\x1b\\\x1b[39m¹"));
        assert_eq!(ansi_result.matches("\n¹ ").count(), 1);
        assert!(!ansi_result.contains('²'));
    }

    #[test]
    fn test_ascii_links_with_bracketed_indices() {
        let doc = doc(vec![
            p_(vec![
                span("Visit "),
                link_text__("https://example.com/docs", "Docs"),
                span(" and "),
                link__("https://example.com/plain"),
                span("."),
            ]),
            h2_("Next section"),
        ]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.link_index_format = LinkIndexFormat::Bracketed;
        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("Docs[1]"));
        assert!(result.contains("[1] https://example.com/docs"));
        assert!(!result.contains("https://example.com/plain["));
    }

    #[test]
    fn test_ascii_mailto_links_skip_footnotes() {
        let doc = doc(vec![p_(vec![
            span("Contact "),
            link_text__("mailto:support@example.com", "support@example.com"),
            span(" or visit "),
            link_text__("https://example.com/docs", "Docs"),
            span("."),
        ])]);

        let mut output = Vec::new();
        Formatter::new_ascii(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("support@example.com"));
        assert!(!result.contains("support@example.com¹"));
        assert!(!result.contains("mailto:"));
        assert!(result.contains("Docs¹"));
        assert!(result.contains("¹ https://example.com/docs"));
    }

    #[test]
    fn test_ansi_mailto_links_skip_indices() {
        let doc = doc(vec![p_(vec![
            span("Contact "),
            link_text__("mailto:support@example.com", "support@example.com"),
            span(" or visit "),
            link_text__("https://example.com/docs", "Docs"),
            span("."),
        ])]);

        let mut output = Vec::new();
        Formatter::new_ansi(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        let mailto_sequence =
            "\x1b]8;id=1;mailto:support@example.com\x1b\\support@example.com\x1b]8;;\x1b\\";
        assert!(
            result.contains(mailto_sequence),
            "expected OSC 8 wrapped mailto link"
        );
        assert!(!result.contains("support@example.com\x1b]8;;\x1b\\\x1b[39m¹"));
        assert!(result.contains("\x1b]8;id=2;https://example.com/docs\x1b\\Docs"));
        assert!(result.contains(
            "¹ \x1b[94m\x1b]8;id=3;https://example.com/docs\x1b\\https://example.com/docs\x1b]8;;\x1b\\"
        ));
        assert!(result.ends_with("\x1b[0m"));
    }

    #[test]
    fn colors_depend_on_the_background() {
        let document = doc(vec![
            p_(vec![
                link_text__("https://a.b", "link"),
                span(" "),
                code__("code"),
            ]),
            code_block__("x"),
        ]);
        let mut style = FormattingStyle::ansi();
        style.wrap_width = 10;
        // The background is unknown.
        let output = render_doc(document.clone(), style.clone());
        assert!(output.contains("\nx\n"), "{output:?}");
        for (is_light, blue, magenta, gray, background) in
            [(true, 34, 35, "90", 255), (false, 94, 95, "2;37", 236)]
        {
            style.set_light_background(is_light);
            let output = render_doc(document.clone(), style.clone());
            let line = "─".repeat(10);
            for expected in [
                format!("\x1b[{blue}m\x1b]8;id=1;https://a.b\x1b\\link\x1b]8;;\x1b\\\x1b[39m"),
                format!("\x1b[{magenta}mcode\x1b[39m"),
                format!("\x1b[48;5;{background}m\x1b[{gray}m{line}\x1b[22;39m\x1b[49m\n"),
                format!("\n\x1b[48;5;{background}mx         \x1b[49m\n"),
            ] {
                assert!(output.contains(&expected), "{expected:?} in {output:?}");
            }
        }
    }

    #[test]
    fn the_color_of_a_link_continues_after_code() {
        let mut link = link_text__("https://a.b", "one ");
        link.children.extend([code__("two"), span(" three four")]);
        let mut style = FormattingStyle::ansi();
        style.enable_osc8_hyperlinks = false;
        style.link_footnotes = false;
        style.wrap_width = 14;
        let output = render_doc(doc(vec![p_(vec![link, span(" five")])]), style);
        assert_eq!(
            output,
            "\x1b[94mone \x1b[95mtwo\x1b[39m\x1b[94m three\x1b[39m\n\
             \x1b[94mfour\x1b[39m five\n\x1b[0m"
        );
    }

    #[test]
    fn quotes_have_a_gray_bar() {
        let quote = quote_(vec![
            p__("one two three"),
            quote_(vec![ul_(vec![li_(vec![p__("four five six")])])]),
            code_block__("x"),
        ]);
        let mut style = FormattingStyle::ansi();
        style.set_light_background(true);
        style.wrap_width = 12;
        let output = render_doc(doc(vec![quote]), style);
        let bar = "\x1b[90m▌ \x1b[22;39m";
        for line in output.lines().take(9) {
            assert!(line.starts_with(bar), "{line:?}");
        }
        let output = ANSI_ESCAPE_REGEX.replace_all(&output, "");
        assert_eq!(
            output,
            "▌ one two\n▌ three\n▌ \n▌ ▌  • four\n▌ ▌    five\n▌ ▌    six\n▌ \n\
             ▌ ──────────\n▌ x         \n▌ ──────────\n"
        );
    }

    #[test]
    fn code_blocks_show_their_language() {
        let first_line = |language: &str, mut style: FormattingStyle| {
            style.wrap_width = 12;
            let code = code_block__("x").with_language(Some(language));
            let output = render_doc(doc(vec![code]), style);
            let output = ANSI_ESCAPE_REGEX.replace_all(&output, "");
            output.lines().next().unwrap().to_string()
        };
        let ansi = FormattingStyle::ansi;
        assert_eq!(first_line("rust", ansi()), "── rust ────");
        assert_eq!(first_line("a-long-language", ansi()), "── a-long-l─");
        assert_eq!(first_line("a\u{1b}[1m\nb", ansi()), "── a␛[1m b ─");
        assert_eq!(first_line("rust", FormattingStyle::ascii()), "-".repeat(12));
    }

    #[test]
    fn code_with_a_background_is_a_rectangle() {
        let mut style = FormattingStyle::ansi();
        style.set_light_background(true);
        style.wrap_width = 11;
        let output = render_doc(doc(vec![code_block__("a\tb\n\n日本語日本語")]), style);
        let output = ANSI_ESCAPE_REGEX.replace_all(&output, "");
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines[1], "a       b  ");
        assert_eq!(lines[3], "日本語日本 ");
        for line in &lines[..6] {
            assert_eq!(UnicodeWidthStr::width(*line), 11, "{line:?}");
        }
    }

    #[test]
    fn test_ansi_links_with_bracketed_indices() {
        let doc = doc(vec![
            p_(vec![
                span("Visit "),
                link_text__("https://example.com/docs", "Docs"),
                span(" and "),
                link__("https://example.com/plain"),
                span("."),
            ]),
            h2_("Next section"),
        ]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ansi();
        style.link_index_format = LinkIndexFormat::Bracketed;
        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b]8;id=1;https://example.com/docs\x1b\\Docs"));
        assert!(result.contains("\x1b]8;;\x1b\\\x1b[39m[1]"));
        assert!(result.contains(
            "[1] \x1b[94m\x1b]8;id=3;https://example.com/docs\x1b\\https://example.com/docs\x1b]8;;\x1b\\"
        ));
    }

    #[test]
    fn test_ansi_wrapped_links_emit_osc8_sequences() {
        let doc = doc(vec![p_(vec![
            span("See "),
            link_text__(
                "https://example.com",
                "this link text will wrap across multiple lines for testing",
            ),
            span(" please."),
        ])]);

        let mut style = FormattingStyle::ansi();
        style.wrap_width = 30;

        let mut output = Vec::new();
        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(
            result.contains("\x1b]8;id=1;https://example.com\x1b\\this"),
            "expected OSC 8 hyperlink start before link text"
        );
        assert!(
            result.contains("\x1b]8;;\x1b\\\n\x1b]8;id=1;https://example.com\x1b\\"),
            "expected OSC 8 hyperlink to close before wrap newline and reopen afterwards:\n{}",
            result
        );
    }

    #[test]
    fn test_superscript_link_list_alignment() {
        let mut spans = Vec::new();
        for i in 1..=10 {
            if i > 1 {
                spans.push(span(", "));
            }
            let target = format!("https://example.com/{}", i);
            let text = format!("Doc{}", i);
            spans.push(link_text__(&target, &text));
        }

        let doc = doc(vec![p_(spans)]);

        let mut output = Vec::new();
        Formatter::new_ascii(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\n ¹ https://example.com/1"));
        assert!(!result.contains("\n¹ https://example.com/1"));
        assert!(result.contains("\n¹⁰ https://example.com/10"));
    }

    #[test]
    fn test_bracketed_link_list_alignment() {
        let mut spans = Vec::new();
        for i in 1..=10 {
            if i > 1 {
                spans.push(span(", "));
            }
            let target = format!("https://example.com/{}", i);
            let text = format!("Doc{}", i);
            spans.push(link_text__(&target, &text));
        }
        let doc = doc(vec![p_(spans)]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.link_index_format = LinkIndexFormat::Bracketed;
        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\n [1] https://example.com/1"));
        assert!(!result.contains("\n[1] https://example.com/1"));
        assert!(result.contains("\n[10] https://example.com/10"));
    }

    #[test]
    fn test_quote_formatting() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![p__("Quoted text")])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("| Quoted text"));
    }

    #[test]
    fn test_list_formatting() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ul_(vec![
            li_(vec![p__("Item 1")]),
            li_(vec![p__("Item 2")]),
        ])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains(" • Item 1"));
        assert!(result.contains(" • Item 2"));
        assert!(result.contains(" • Item 1\n\n • Item 2"));
    }

    #[test]
    fn test_ordered_list_formatting() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ol_(vec![
            li_(vec![p__("First")]),
            li_(vec![p__("Second")]),
        ])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains(" 1. First"));
        assert!(result.contains(" 2. Second"));
        assert!(result.contains(" 1. First\n\n 2. Second"));
    }

    #[test]
    fn test_list_item_multiple_paragraphs() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ul_(vec![li_(vec![
            p__("Primary text."),
            p__("Follow-up paragraph."),
        ])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains(" • Primary text."));
        assert!(result.contains("   \n   Follow-up paragraph."));
        assert!(!result.contains(" • Follow-up paragraph."));
    }

    #[test]
    fn test_list_item_forced_newline_spacing() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ul_(vec![li_(vec![p_(vec![span(
            "First line\nSecond line",
        )])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains(" • First line\n   Second line"));
    }

    #[test]
    fn test_nested_list_item_additional_paragraphs_spacing() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        // Ensure a list item that only contains another list shows both bullets, but only on the first line
        let doc = doc(vec![ul_(vec![li_(vec![ul_(vec![li_(vec![
            p__("Inner item primary text."),
            p__("Inner item follow-up paragraph."),
        ])])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains(" •  • Inner item primary text."));
        assert!(result.contains("      Inner item follow-up paragraph."));
        assert!(!result.contains("• Inner item follow-up paragraph."));
    }

    #[test]
    fn test_list_item_only_nested_ordered_list_shows_bullet() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ul_(vec![li_(vec![ol_(vec![
            li_(vec![p__("First")]),
            li_(vec![p__("Second")]),
        ])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        let bullet_index = lines
            .iter()
            .position(|line| *line == " •  1. First")
            .expect("Bullet line with first ordered entry missing");

        let first_entry = lines
            .get(bullet_index + 1)
            .expect("Expected spacer after first ordered list entry");
        assert!(first_entry.trim().is_empty());

        let second_entry = lines
            .iter()
            .skip(bullet_index + 2)
            .find(|line| line.trim_start().starts_with("2. Second"))
            .expect("Second ordered list entry missing");
        assert!(second_entry.starts_with("    2. Second"));
    }

    #[test]
    fn test_quote_multiple_paragraphs_spacing() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![
            p__("Paragraph one."),
            p__("Paragraph two."),
        ])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("| Paragraph one."));
        assert!(result.contains("| \n| Paragraph two."));
    }

    #[test]
    fn test_quote_list_spacing() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![ul_(vec![
            li_(vec![p__("Item 1")]),
            li_(vec![p__("Item 2")]),
        ])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("|  • Item 1"));
        assert!(result.contains("| \n|  • Item 2"));
    }

    #[test]
    fn test_quote_list_with_nested_quote_spacing() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![
            p__("Please see, how the following list is part of a quote and contains nested paragraphs."),
            ul_(vec![
                li_(vec![p__("This is a paragraph inside of a quoted paragraph")]),
                li_(vec![
                    p__("This bullet points contains another quote:"),
                    quote_(vec![p_(vec![span(
                        "You can never have enough nesting of paragraphs.\n   —Robert Lillack",
                    )])]),
                ]),
            ]),
        ])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let bullet_count = result.matches(" • ").count();
        assert_eq!(bullet_count, 2);
        assert!(result.contains("|  • This bullet points contains another quote:"));
        assert!(result.contains("|    | You can never have enough nesting of paragraphs."));
        assert!(result.contains("|    |    —Robert Lillack"));
        assert!(!result.contains("|  • |"));
    }

    #[test]
    fn test_quote_list_with_nested_quote_blank_line_indent() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![ul_(vec![li_(vec![
            p__("Para 1"),
            quote_(vec![p__("Para 2")]),
        ])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        println!("{}", result);
        let lines: Vec<&str> = result.lines().collect();
        let para1_index = lines
            .iter()
            .position(|line| *line == "|  • Para 1")
            .expect("Para 1 line missing");

        assert_eq!(lines.get(para1_index + 1), Some(&"|    "));
        assert_eq!(lines.get(para1_index + 2), Some(&"|    | Para 2"));
    }

    #[test]
    fn test_quote_list_with_nested_quote_blank_line_indent_ansi() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![quote_(vec![ul_(vec![li_(vec![
            p__("Para 1"),
            quote_(vec![p__("Para 2")]),
        ])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.ends_with("\n\x1b[0m"));
        let result = ANSI_ESCAPE_REGEX.replace_all(&result, "");
        let lines: Vec<&str> = result.lines().collect();
        let para1_index = lines
            .iter()
            .position(|line| *line == "▌  • Para 1")
            .expect("Para 1 line missing");

        assert_eq!(lines.get(para1_index + 1), Some(&"▌    "));
        assert_eq!(lines.get(para1_index + 2), Some(&"▌    ▌ Para 2"));
    }

    #[test]
    fn test_quote_list_with_nested_quote_intro_inside_quote() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![quote_(vec![ul_(vec![li_(vec![quote_(vec![
            p__("Para 1"),
            p__("Para 2"),
        ])])])])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        let para1_index = lines
            .iter()
            .position(|line| *line == "|  • | Para 1")
            .expect("Para 1 line missing");

        assert_eq!(lines.get(para1_index + 1), Some(&"|    | "));
        assert_eq!(lines.get(para1_index + 2), Some(&"|    | Para 2"));
    }

    #[test]
    fn test_quotes_at_start_of_list_items() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![ul_(vec![
            li_(vec![quote_(vec![p__("first"), p__("second")])]),
            li_(vec![quote_(vec![p__("only one")])]),
        ])]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(
            result.trim_end(),
            " • | first\n   | \n   | second\n\n • | only one"
        );
    }

    #[test]
    fn test_lists_at_start_of_list_items() {
        let bullets = || ul_(vec![li_(vec![p__("a")]), li_(vec![p__("b")])]);
        let checklist = || {
            Paragraph::new_checklist().with_checklist_items(vec![
                ChecklistItem::new(true).with_content(vec![span("a")]),
                ChecklistItem::new(false).with_content(vec![span("b")]),
            ])
        };

        for (paragraph, expected) in [
            (bullets(), " •  • a\n   \n    • b"),
            (quote_(vec![bullets()]), " • |  • a\n   | \n   |  • b"),
            (checklist(), " • [✓] a\n   [ ] b"),
            (quote_(vec![checklist()]), " • | [✓] a\n   | [ ] b"),
        ] {
            let mut output = Vec::new();
            Formatter::new_ascii(&mut output)
                .write_document(&doc(vec![ul_(vec![li_(vec![paragraph])])]))
                .unwrap();
            assert_eq!(String::from_utf8(output).unwrap().trim_end(), expected);
        }
    }

    #[test]
    fn test_numbered_items_starting_with_lists_show_number() {
        let bullets = ul_(vec![li_(vec![p__("a")]), li_(vec![p__("b")])]);
        let checklist = Paragraph::new_checklist().with_checklist_items(vec![
            ChecklistItem::new(true).with_content(vec![span("c")]),
            ChecklistItem::new(false).with_content(vec![span("d")]),
        ]);

        let mut output = Vec::new();
        Formatter::new_ascii(&mut output)
            .write_document(&doc(vec![ol_(vec![
                li_(vec![bullets]),
                li_(vec![checklist]),
            ])]))
            .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap().trim_end(),
            " 1.  • a\n    \n     • b\n\n 2. [✓] c\n    [ ] d"
        );
    }

    #[test]
    fn test_wrap_width() {
        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.wrap_width = 20; // Very short for testing
        let mut formatter = Formatter::new(&mut output, style);

        let doc = doc(vec![p__(
            "This is a very long line that should definitely be wrapped",
        )]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        // Should contain line breaks due to wrapping
        let lines: Vec<&str> = result.lines().collect();
        assert!(lines.len() > 1);
    }

    #[test]
    fn test_wrap_width_with_left_padding() {
        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.wrap_width = 10;
        style.left_padding = 4;
        let mut formatter = Formatter::new(&mut output, style);

        let doc = doc(vec![p__("123456 7890 1234")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().filter(|line| !line.is_empty()).collect();

        assert!(lines.len() >= 2);
        assert!(lines.iter().all(|line| line.starts_with("    ")));
        assert!(lines[0].chars().count() <= 10);
        assert!(lines[1].contains("7890"));
        assert!(lines.iter().any(|line| line.contains("1234")));
    }

    #[test]
    fn test_header2_wraps_and_underlines_to_longest_line() {
        let doc = doc(vec![h2_(
            "A level two header that definitely needs to wrap across multiple segments",
        )]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.wrap_width = 30;

        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        let non_empty: Vec<&str> = result
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert!(
            non_empty.len() >= 2,
            "expected at least header text and underline lines, got {:?}",
            non_empty
        );

        let underline_index = non_empty
            .iter()
            .position(|line| line.chars().all(|ch| ch == '=' || ch.is_whitespace()))
            .expect("expected underline made of '=' characters");
        let header_lines = &non_empty[..underline_index];
        assert!(
            !header_lines.is_empty(),
            "expected header text lines before underline"
        );

        let max_line_width = header_lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0);
        assert!(
            max_line_width <= 30,
            "wrapped header line exceeds configured width ({max_line_width})"
        );

        let underline_width = non_empty[underline_index]
            .chars()
            .filter(|ch| *ch == '=')
            .count();
        assert_eq!(underline_width, max_line_width);
    }

    #[test]
    fn test_header1_wraps_when_text_exceeds_width() {
        let doc = doc(vec![h1_(
            "This level-one heading is long enough that it should wrap in the formatter output",
        )]);

        let mut output = Vec::new();
        let mut style = FormattingStyle::ascii();
        style.wrap_width = 24;

        Formatter::new(&mut output, style)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert!(
            lines.len() >= 2,
            "expected heading text to wrap across multiple lines, got {:?}",
            lines
        );

        for line in &lines {
            assert!(
                line.chars().count() <= 24,
                "header line '{line}' exceeds configured wrap width"
            );
        }
    }

    #[test]
    fn test_header_formatting_ascii() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![h1_("Heading"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 8);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());
        assert!(lines[2].is_empty());

        let header_line = lines[3];
        assert_eq!(header_line.trim(), "Heading");

        let leading_spaces = header_line.len() - header_line.trim_start().len();
        let expected_padding = (super::DEFAULT_WRAP_WIDTH - header_line.trim().len()) / 2;
        assert_eq!(leading_spaces, expected_padding);

        assert!(lines[4].is_empty());
        assert!(lines[5].is_empty());
        assert!(lines[6].is_empty());
        assert_eq!(lines[7], "Following text");
    }

    #[test]
    fn test_header_formatting_ansi() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![h1_("Heading"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b[1m"));
        assert!(result.contains("\x1b[22m"));

        let lines: Vec<&str> = result.split('\n').collect();
        assert!(lines.len() >= 9);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());
        assert!(lines[2].is_empty());

        let header_line = lines[3];
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
        let header_plain = ansi_regex.replace_all(header_line, "").to_string();
        assert_eq!(header_plain.trim(), "Heading");

        let leading_spaces = header_plain.len() - header_plain.trim_start().len();
        let expected_padding = (super::DEFAULT_WRAP_WIDTH - header_plain.trim().len()) / 2;
        assert_eq!(leading_spaces, expected_padding);

        assert!(lines[4].is_empty());
        assert!(lines[5].is_empty());
        assert!(lines[6].is_empty());
        assert!(lines[7].starts_with("Following text"));
        assert_eq!(lines[8], "\x1b[0m");
    }

    #[test]
    fn test_header2_formatting_ascii() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![h2_("Heading 2"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 8);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());
        assert!(lines[2].is_empty());

        assert_eq!(lines[3], "Heading 2");
        assert!(lines[4].chars().all(|c| c == '='));
        assert_eq!(lines[4].chars().count(), lines[3].trim().chars().count());

        assert!(lines[5].is_empty());
        assert!(lines[6].is_empty());
        assert_eq!(lines[7], "Following text");
    }

    #[test]
    fn test_header2_formatting_ansi() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![h2_("Heading 2"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b[1m"));

        let lines: Vec<&str> = result.split('\n').collect();
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();

        assert!(lines.len() >= 9);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());
        assert!(lines[2].is_empty());

        let header_plain = ansi_regex.replace_all(lines[3], "").to_string();
        assert_eq!(header_plain.trim(), "Heading 2");

        let underline = ansi_regex.replace_all(lines[4], "");
        assert!(underline.chars().all(|c| c == '═'));
        assert_eq!(
            underline.chars().count(),
            header_plain.trim().chars().count()
        );

        assert!(lines[5].is_empty());
        assert!(lines[6].is_empty());
        assert!(lines[7].starts_with("Following text"));
        assert_eq!(lines[8], "\x1b[0m");
    }

    #[test]
    fn test_header3_formatting_ascii() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![h3_("Heading 3"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 6);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());

        assert_eq!(lines[2], "Heading 3");
        assert!(lines[3].chars().all(|c| c == '-'));
        assert_eq!(lines[3].chars().count(), lines[2].trim().chars().count());

        assert!(lines[4].is_empty());
        assert_eq!(lines[5], "Following text");
    }

    #[test]
    fn test_header3_formatting_ansi() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ansi(&mut output);

        let doc = doc(vec![h3_("Heading 3"), p__("Following text")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert!(result.contains("\x1b[1m"));

        let lines: Vec<&str> = result.split('\n').collect();
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();

        assert!(lines.len() >= 7);
        assert!(lines[0].is_empty());
        assert!(lines[1].is_empty());

        let header_plain = ansi_regex.replace_all(lines[2], "").to_string();
        assert_eq!(header_plain.trim(), "Heading 3");

        let underline = ansi_regex.replace_all(lines[3], "");
        assert!(underline.chars().all(|c| c == '─'));
        assert_eq!(
            underline.chars().count(),
            header_plain.trim().chars().count()
        );

        assert!(lines[4].is_empty());
        assert!(lines[5].starts_with("Following text"));
        assert_eq!(lines[6], "\x1b[0m");
    }

    #[test]
    fn test_heading_spacing_collapse() {
        let mut output = Vec::new();
        let mut formatter = Formatter::new_ascii(&mut output);

        let doc = doc(vec![h2_("Heading 2"), h3_("Heading 3")]);

        formatter.write_document(&doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        let lines: Vec<&str> = result.lines().collect();
        let h2_idx = lines.iter().position(|line| line == &"Heading 2").unwrap();
        let h2_underline_idx = h2_idx + 1;
        let h3_idx = lines.iter().position(|line| line == &"Heading 3").unwrap();

        assert!(lines[h2_underline_idx].chars().all(|c| c == '='));
        let blank_count = h3_idx.saturating_sub(h2_underline_idx + 1);
        assert_eq!(blank_count, 2);
        assert!(lines[h3_idx + 1].chars().all(|c| c == '-'));
    }

    #[test]
    fn renders_table_as_ascii_grid() {
        use crate::{Paragraph, TableCell, TableRow};

        let rows = vec![
            TableRow::new().with_cells(vec![
                TableCell::new_header().with_content(vec![Span::new_text("Name")]),
                TableCell::new_header().with_content(vec![Span::new_text("Age")]),
            ]),
            TableRow::new().with_cells(vec![
                TableCell::new_data().with_content(vec![Span::new_text("Alice")]),
                TableCell::new_data().with_content(vec![Span::new_text("30")]),
            ]),
            TableRow::new().with_cells(vec![
                TableCell::new_data().with_content(vec![Span::new_text("Bob")]),
                TableCell::new_data().with_content(vec![Span::new_text("25")]),
            ]),
        ];
        let table = Paragraph::new_table().with_rows(rows);
        let doc = Document::new().with_paragraphs(vec![table]);

        let mut output = Vec::new();
        Formatter::new_ascii(&mut output)
            .write_document(&doc)
            .unwrap();
        let result = String::from_utf8(output).unwrap();

        let expected = "+-------+-----+\n\
                        | Name  | Age |\n\
                        +-------+-----+\n\
                        | Alice | 30  |\n\
                        +-------+-----+\n\
                        | Bob   | 25  |\n\
                        +-------+-----+\n";
        assert_eq!(result, expected);
    }

    #[test]
    fn renders_large_document_quickly() {
        let data = include_str!("../../tests/snapshots/markdown/import/progit1-de.snap.ftml");
        let doc = parse(Cursor::new(data.as_bytes())).expect("failed to parse FTML fixture");

        let mut output = Vec::new();
        let start = Instant::now();
        Formatter::new_ascii(&mut output)
            .write_document(&doc)
            .expect("render should succeed");
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_secs(5),
            "Rendering took {elapsed:?}"
        );
        assert!(!output.is_empty());
    }
}
