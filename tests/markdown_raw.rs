//! Markup in Markdown files that the document model has no equivalent for.

use std::io::Cursor;

use tdoc::{markdown, Document, Paragraph, SourceFormat, Span};

fn parse(source: &str) -> Document {
    markdown::parse(Cursor::new(source)).expect("parse Markdown")
}

fn write(document: &Document) -> String {
    let mut output = Vec::new();
    markdown::write(&mut output, document).expect("write Markdown");
    String::from_utf8(output).expect("UTF-8 output")
}

fn raw_sources(spans: &[Span]) -> Vec<&str> {
    let of_span = |span| match Span::raw_source(span, SourceFormat::Markdown) {
        Some(source) => vec![source],
        None => raw_sources(&span.children),
    };
    spans.iter().flat_map(of_span).collect()
}

fn text(spans: &[Span]) -> String {
    let of_span = |span: &Span| format!("{}{}", span.text, text(&span.children));
    spans.iter().map(of_span).collect()
}

/// The sources of the first paragraph, and what it looks like without them.
fn check(source: &str, raw: &[&str], display: &str) {
    let document = parse(source);
    let content = document.paragraphs[0].content();
    assert_eq!(raw_sources(content), raw, "{source:?}");
    assert_eq!(text(content), display, "{source:?}");
    // The whole point: nothing is lost when the paragraph is written.
    assert_eq!(write(&document), source);
    assert_eq!(parse(&write(&document)), document, "{source:?}");
}

#[test]
fn inline_markup() {
    check(
        "An ![im*a*ge](a.png \"Title\") here\n",
        &["![im*a*ge](a.png \"Title\")"],
        "An image here",
    );
    check("![](a.png)\n", &["![](a.png)"], "a.png");
    check(
        "[![Badge](b.svg)](https://example.com) x\n",
        &["![Badge](b.svg)"],
        "Badge x",
    );
    check(
        "Press <kbd title=\"a  b\">Ctrl</kbd><br/>\n",
        &["<kbd title=\"a  b\">", "</kbd>", "<br/>"],
        "Press <kbd title=\"a  b\">Ctrl</kbd><br/>",
    );
    check(
        "Not <!-- a  comment --> seen\n",
        &["<!-- a  comment -->"],
        "Not  seen",
    );
    check("Text[^1]\n\n[^1]: Note\n", &["[^1]"], "Text[^1]");
    // These have an equivalent.
    check("<mark>a</mark> <u>b</u>\n", &[], "a b");
}

#[test]
fn inline_markup_on_several_lines() {
    let document = parse("> - a <kbd\n>     id=\"x\"> ![b\n>   c][]\n>\n> [b c]: d\n");
    let list = &document.paragraphs[0].children()[0];
    let content = list.entries()[0][0].content();
    assert_eq!(raw_sources(content), ["<kbd id=\"x\">", "![b c][]"]);
}

#[test]
fn html_blocks() {
    let html = "<table>\n  <tr>\n- <td>\n> </td>\n# </tr>\n</table>";
    check(&format!("{html}\n"), &[html], html);

    let source = "- One\n\n  <div\n    class=\"a\">\n- Two\n";
    let document = parse(source);
    let html = document.paragraphs[0].entries()[0][1].content();
    assert_eq!(raw_sources(html), ["<div\n  class=\"a\">"]);
    assert_eq!(parse(&write(&document)), document);

    assert!(parse("<!-- just\n\na comment -->\n").is_empty());
}

#[test]
fn long_html_is_not_wrapped() {
    let html = format!("<p title=\"{}\">", "word ".repeat(40));
    check(&format!("{html}\n"), &[&html], &html);
    let inline = format!("Text <a title=\"{}\">\n", "word ".repeat(40));
    // It would be an HTML block if it was at the start of a line.
    assert_eq!(write(&parse(&inline)), inline);
    let source = format!("{}<!-- c --> {}\n", "word ".repeat(15), "word ".repeat(5));
    let document = parse(&source);
    assert_eq!(parse(&write(&document)), document);
}

#[test]
fn footnotes() {
    check("[^1]: A **note**.\n", &["[^1]: "], "[^1]: A note.");
    let source = "[^long]: First.\n\n    Second.\n";
    let document = parse(source);
    assert_eq!(document.paragraphs.len(), 1);
    assert_eq!(write(&document), source);
}

#[test]
fn alerts() {
    // Those without a title are in `alerts.rs`.
    for source in [
        "> [!tip]- With a title\n> Some *text*.\n",
        "> [!WARNING] Title\n>\n> Below\n",
    ] {
        let document = parse(source);
        assert_eq!(
            write(&document).replace('_', "*").replace("> \n", ">\n"),
            source
        );
    }
    let document = parse("> [!NOTE] Title\n> Text\n");
    assert_eq!(document.paragraphs[0].alert(), None);
    assert_eq!(
        text(document.paragraphs[0].children()[0].content()),
        "[!NOTE] Title Text"
    );
    // The quote ends where it did before.
    let source = "- > [!NOTE]  \n  > *a*\n  > b\n\n  c\n\n> [!TIP]\n\nTerm\n  : > [!TIP] *a\n    > b*\n\nEnd\n";
    let parsed = markdown::parse_with_source(Cursor::new(source)).expect("parse Markdown");
    assert_eq!(parsed.document().paragraphs.len(), 4);
    let mut output = Vec::new();
    markdown::write_spliced(&mut output, &parsed, parsed.document()).expect("write Markdown");
    assert_eq!(String::from_utf8(output).unwrap(), source);
    // Links and other brackets are none of these.
    assert!(raw_sources(parse("> [!a b]\n> c\n").paragraphs[0].children()[0].content()).is_empty());
}

#[test]
fn other_formats_ignore_the_source() {
    let source = "<div>\n\n![Alt](a.png \"Title\") <kbd>x</kbd><!-- c -->\n";
    let mut html = Vec::new();
    tdoc::html::write(&mut html, &parse(source)).expect("write HTML");
    let html = String::from_utf8(html).expect("UTF-8 output");
    assert!(html.contains("&lt;div>"), "{html}");
    assert!(
        html.contains("<a href=\"a.png\">Alt</a> &lt;kbd>x&lt;/kbd>"),
        "{html}"
    );
    assert!(!html.contains("Title") && !html.contains("<!--"), "{html}");
}

#[test]
fn source_wins_over_content() {
    let span = Span::new_text("shown").with_raw(SourceFormat::Markdown, "<b>*written*</b>");
    let foreign = Span::new_text(" *shown*").with_raw(SourceFormat::Html, "<i>");
    let document = Document::new()
        .with_paragraphs(vec![Paragraph::new_text().with_content(vec![span, foreign])]);
    assert_eq!(write(&document), "<b>*written*</b> \\*shown\\*\n");
}
