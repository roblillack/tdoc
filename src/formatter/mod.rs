//! Render documents to formatted plain text suitable for terminals or logs.

mod layout;
mod styled;

use crate::{Document, InlineStyle};
use layout::{printable, Item, Lines, Mark};
use std::collections::HashMap;
use std::io::Write;

pub use styled::{lay_out, Decoration, StyledLine, StyledSpan, StyledText};

const DEFAULT_WRAP_WIDTH: usize = 72;
const DEFAULT_QUOTE_PREFIX: &str = "| ";
const DEFAULT_UNORDERED_LIST_ITEM_PREFIX: &str = " • ";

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
    /// What to put on the left of alerts, in the order of
    /// [`AlertKind::ALL`](crate::AlertKind::ALL). Without it,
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
}

impl<W: Write> Formatter<W> {
    /// Creates a formatter over the given writer with the provided style.
    pub fn new(writer: W, style: FormattingStyle) -> Self {
        Self { style, writer }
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
        let Lines { lines, links } = Lines::for_terminal(document, &self.style);
        for line in lines {
            let mut output = String::with_capacity(line.len() + 1);
            for item in &line {
                self.push_item(&mut output, item, &links);
            }
            output.push('\n');
            self.writer.write_all(output.as_bytes())?;
        }
        self.writer.write_all(self.style.reset_styles.as_bytes())
    }

    fn push_item(&self, output: &mut String, item: &Item, links: &[String]) {
        let (mark, is_start) = match item {
            Item::Char(ch) => return output.push(*ch),
            Item::Escape(sequence) => return output.push_str(sequence),
            Item::Begin(mark) => (mark, true),
            Item::End(mark) => (mark, false),
        };
        let tags = match mark {
            Mark::Style(style) => self.style.text_styles.get(style),
            Mark::CodeBlock => Some(&self.style.code_block_style),
            Mark::Line => Some(&self.style.line_style),
            Mark::Link(index) => {
                if is_start {
                    // A target carrying `\x07` or `\x1b\\` would end the sequence early and
                    // hand the rest of itself to the terminal as commands.
                    let target = links[*index].chars().map(printable);
                    output.push_str(&format!("\x1b]8;id={};", index + 1));
                    output.extend(target);
                } else {
                    output.push_str("\x1b]8;;");
                }
                return output.push_str("\x1b\\");
            }
            Mark::Rule => {
                // The ANSI style carries a non-empty reset sequence; plain ASCII does
                // not, which is how we know whether escapes are meaningful here.
                if !self.style.reset_styles.is_empty() {
                    output.push_str(if is_start { "\x1b[2m" } else { "\x1b[22m" });
                }
                return;
            }
            // Its prefix has escape sequences of its own.
            Mark::Alert(_) => return,
        };
        if let Some(tags) = tags {
            output.push_str(if is_start { &tags.begin } else { &tags.end });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::layout::{allocate_table_widths, proportional_split};
    use super::*;
    use crate::ftml::parse;
    use crate::test_helpers::*;
    use crate::{ChecklistItem, Paragraph, Span, TableCell, TableRow};
    use once_cell::sync::Lazy;
    use regex::Regex;
    use std::io::Cursor;
    use std::time::{Duration, Instant};
    use unicode_width::UnicodeWidthStr;

    static ANSI_ESCAPE_REGEX: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"\x1b\[[0-9;]*m").expect("valid ANSI escape regex"));
    static OSC8_ESCAPE_REGEX: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"\x1b]8;[^\x1b]*\x1b\\").expect("valid OSC8 escape regex"));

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
    fn words_broken_in_a_table_cell_keep_their_style() {
        let table = Paragraph::new_table().with_rows(vec![TableRow::new().with_cells(vec![
            TableCell::new_data().with_content(vec![code__("abcd")]),
        ])]);
        let mut style = FormattingStyle::ansi();
        style.wrap_width = 6;
        let output = render_doc(doc(vec![table]), style);
        assert!(output.contains("│ \x1b[95mab\x1b[39m │"), "{output:?}");
        assert!(output.contains("│ \x1b[95mcd\x1b[39m │"), "{output:?}");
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
