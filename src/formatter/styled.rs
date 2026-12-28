//! Text that has been laid out, for programs that draw it themselves.

use super::layout::Lines;
use super::FormattingStyle;
use crate::{AlertKind, Document, InlineStyle};
use std::fmt;

/// A document that has been broken into lines by [`lay_out`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyledText {
    pub lines: Vec<StyledLine>,
    /// The targets of all links, in the order in which the links are shown. The same
    /// target is in here once for each link that leads to it.
    pub links: Vec<String>,
}

/// A line of [`StyledText`]. Displaying it gives its text alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyledLine {
    pub spans: Vec<StyledSpan>,
}

/// A piece of a [`StyledLine`] that looks the same from its start to its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyledSpan {
    /// Has no control characters other than tabs.
    pub text: String,
    /// The styles of the text, from the outermost to the innermost.
    pub styles: Vec<InlineStyle>,
    /// The index in [`StyledText::links`] of the link that this is a part of. All parts of
    /// the same link have the same one, on whichever lines they are.
    pub link: Option<usize>,
    /// Whether this belongs to a code block, including the space that fills it up.
    pub is_code_block: bool,
    /// What this is, unless it is from the document.
    pub decoration: Option<Decoration>,
}

/// Something in the text that is not from the document, and usually less prominent. List
/// markers and the borders of tables are treated like text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decoration {
    /// The lines of headings and code blocks, and what is in front of quotes.
    Line,
    /// A thematic break.
    Rule,
    /// What is in front of an alert, and its kind if it is one of [`AlertKind::ALL`].
    Alert(Option<AlertKind>),
}

impl StyledSpan {
    pub(super) fn looks_like(&self, other: &Self) -> bool {
        self.styles == other.styles
            && self.link == other.link
            && self.is_code_block == other.is_code_block
            && self.decoration == other.decoration
    }
}

impl fmt::Display for StyledLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.spans
            .iter()
            .try_for_each(|span| f.write_str(&span.text))
    }
}

/// Breaks a document into the same lines as a [`Formatter`](super::Formatter) does, but
/// describes how they look instead of using escape sequences.
///
/// The escape sequences in `style` are not used. If it has a style for code blocks, these
/// are filled up to the wrap width. Based on [`FormattingStyle::ascii`], some lines can
/// have more spaces at their ends, or break in another place because of these.
///
/// # Examples
///
/// ```
/// use tdoc::formatter::{lay_out, FormattingStyle};
/// use tdoc::{Document, InlineStyle, Paragraph, Span};
///
/// let link = Span::new_styled(InlineStyle::Link)
///     .with_children(vec![Span::new_text("the docs")])
///     .with_link_target("https://example.com/");
/// let document = Document::new().with_paragraphs(vec![
///     Paragraph::new_text().with_content(vec![Span::new_text("See "), link]),
/// ]);
///
/// let mut style = FormattingStyle::ansi();
/// style.link_footnotes = false;
/// let text = lay_out(&document, &style);
///
/// assert_eq!(text.lines[0].to_string(), "See the docs");
/// let span = &text.lines[0].spans[1];
/// assert_eq!(span.styles, [InlineStyle::Link]);
/// assert_eq!(text.links[span.link.unwrap()], "https://example.com/");
/// ```
pub fn lay_out(document: &Document, style: &FormattingStyle) -> StyledText {
    Lines::with_all_marks(document, style).into_styled(style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formatter::Formatter;
    use std::io::Cursor;

    fn styled(html: &str, width: usize) -> StyledText {
        let document = crate::html::parse(Cursor::new(html)).unwrap();
        lay_out(&document, &style(width))
    }

    fn style(width: usize) -> FormattingStyle {
        let mut style = FormattingStyle::ansi();
        style.wrap_width = width;
        style.link_footnotes = false;
        style
    }

    /// The parts of each link, line by line.
    fn links(text: &StyledText) -> Vec<Vec<String>> {
        let mut links = vec![Vec::new(); text.links.len()];
        for line in &text.lines {
            for index in 0..text.links.len() {
                let spans = line.spans.iter().filter(|span| span.link == Some(index));
                let part: String = spans.map(|span| span.text.as_str()).collect();
                if !part.is_empty() {
                    links[index].push(part);
                }
            }
        }
        links
    }

    #[test]
    fn the_text_is_that_of_the_formatter() {
        let html = "<h1>Title</h1><h2>Second</h2><p>One <b>two <i>three</i></b><br>four</p>\
            <ul><li>a<ol><li><a href='https://a.b/'>b c d e f</a></ol></ul><hr>\
            <blockquote><p>q<pre>x\n\ty</pre></blockquote>\
            <table><tr><th>a b c d e<th>f<tr><td><code>g</code><td>h i j k</table>";
        let document = crate::html::parse(Cursor::new(html)).unwrap();
        for width in [12, 20, 60] {
            let mut style = style(width);
            style.text_styles.clear();
            style.enable_osc8_hyperlinks = false;
            style.reset_styles.clear();
            style.quote_prefix = "> ".to_string();
            let mut output = Vec::new();
            Formatter::new(&mut output, style.clone())
                .write_document(&document)
                .unwrap();
            let output = String::from_utf8(output).unwrap();
            let lines = output.lines().map(|line| {
                let line = line.replace(&style.line_style.begin, "");
                line.replace(&style.line_style.end, "")
            });
            let text = lay_out(&document, &style);
            let text = text.lines.iter().map(StyledLine::to_string);
            assert_eq!(text.collect::<Vec<_>>(), lines.collect::<Vec<_>>());
        }
    }

    #[test]
    fn styles_are_listed_from_the_outside_in() {
        let text = styled(
            "<p>a <b>b <a href='x:y'>c <code>d</code> e</a></b> f</p>",
            40,
        );
        use InlineStyle::{Bold, Code, Link};
        let spans: Vec<_> = text.lines[0]
            .spans
            .iter()
            .map(|span| (span.text.as_str(), span.styles.as_slice(), span.link))
            .collect();
        assert_eq!(
            spans,
            [
                ("a ", &[][..], None),
                ("b ", &[Bold], None),
                ("c ", &[Bold, Link], Some(0)),
                ("d", &[Bold, Link, Code], Some(0)),
                (" e", &[Bold, Link], Some(0)),
                (" f", &[], None),
            ]
        );
    }

    #[test]
    fn text_without_a_style_is_not_marked() {
        let text = styled("<p>&nbsp; a <b>b</b></p>", 20);
        assert_eq!(text.lines[0].to_string(), "  a b");
        assert_eq!(text.lines[0].spans[0].styles, []);
    }

    #[test]
    fn links_are_known_on_every_line() {
        let text = styled(
            "<p><a href='x:1'>one two three</a> <a href='x:2'>four</a> <a href='x:1'>five</a></p>\
             <table><tr><th>A<th>B<tr><td><a href='x:3'>a b c d e f</a><td><a href='x:4'>g h i j k l</a></table>",
            16,
        );
        assert_eq!(text.links, ["x:1", "x:2", "x:1", "x:3", "x:4"]);
        assert_eq!(
            links(&text),
            [
                vec!["one two three"],
                vec!["four"],
                vec!["five"],
                vec!["a b c", "d e f"],
                vec!["g h", "i j", "k l"],
            ]
        );
    }

    #[test]
    fn code_blocks_keep_their_links() {
        let link = crate::Span::new_styled(InlineStyle::Link)
            .with_link_target("x:1")
            .with_children(vec![crate::Span::new_text("abcdef\nghi")]);
        let code = crate::Paragraph::new_code_block().with_content(vec![
            crate::Span::new_text("1 "),
            link,
            crate::Span::new_text(" 2"),
        ]);
        let document = Document::new().with_paragraphs(vec![code]);
        let mut style = style(6);
        style.set_light_background(true);
        let text = lay_out(&document, &style);
        assert_eq!(links(&text), [["abcd", "ef", "ghi"]]);
        let lines: Vec<_> = text.lines.iter().map(StyledLine::to_string).collect();
        assert_eq!(lines, ["──────", "1 abcd", "ef    ", "ghi 2 ", "──────"]);
        let mut spans = text.lines.iter().flat_map(|line| &line.spans);
        assert!(spans.all(|span| span.is_code_block));
    }

    #[test]
    fn what_is_not_from_the_document_is_told_apart() {
        let text = styled("<h2>c</h2><blockquote><p>a</p></blockquote><hr>", 20);
        let decorations = |text: &StyledText| {
            let spans = text.lines.iter().flat_map(|line| line.spans.clone());
            spans
                .filter_map(|span| Some((span.text, span.decoration?)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            decorations(&text),
            [
                ("═".to_string(), Decoration::Line),
                ("▌ ".to_string(), Decoration::Line),
                ("───── • ─────".to_string(), Decoration::Rule),
            ]
        );

        let tip = crate::Paragraph::new_alert(AlertKind::Tip).with_children(vec![
            crate::Paragraph::new_text().with_content(vec![crate::Span::new_text("b")]),
        ]);
        let text = lay_out(&Document::new().with_paragraphs(vec![tip]), &style(20));
        let bar = ("▌ ".to_string(), Decoration::Alert(Some(AlertKind::Tip)));
        assert!(decorations(&text).iter().all(|part| *part == bar));
    }

    #[test]
    fn control_characters_of_the_document_are_replaced() {
        let text = styled("<p>a\u{1b}[31mb</p><pre>c\u{7}</pre>", 20);
        assert_eq!(text.lines[0].to_string(), "a␛[31mb");
        assert!(text.lines[3].to_string().starts_with("c␇"));
    }
}
