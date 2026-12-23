//! Footnotes in all formats.

use std::io::Cursor;

use tdoc::formatter::{Formatter, FormattingStyle, LinkIndexFormat};
use tdoc::{asciidoc, ftml, gemini, html, markdown, Document, InlineStyle, Paragraph, Span};

fn parse(source: &str) -> Document {
    markdown::parse(Cursor::new(source)).expect("parse Markdown")
}

fn parse_html(source: &str) -> Document {
    html::parse(Cursor::new(source)).expect("parse HTML")
}

fn parse_asciidoc(source: &str) -> Document {
    asciidoc::parse(Cursor::new(source)).expect("parse AsciiDoc")
}

fn to_string(write: impl FnOnce(&mut Vec<u8>) -> std::io::Result<()>) -> String {
    let mut output = Vec::new();
    write(&mut output).expect("write document");
    String::from_utf8(output).expect("UTF-8 output")
}

fn to_markdown(document: &Document) -> String {
    to_string(|output| markdown::write(output, document))
}

fn to_html(document: &Document) -> String {
    to_string(|output| html::write(output, document))
}

fn to_asciidoc(document: &Document) -> String {
    to_string(|output| asciidoc::write(output, document))
}

fn render(source: &str, style: FormattingStyle) -> String {
    to_string(|output| Formatter::new(output, style).write_document(&parse(source)))
}

fn render_ascii(source: &str) -> String {
    render(source, FormattingStyle::ascii())
}

fn text(text: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(text)])
}

fn footnote(label: &str, content: &str) -> Paragraph {
    Paragraph::new_footnote(label).with_children(vec![text(content)])
}

#[test]
fn markdown() {
    let source = "Text[^1].\n\n[^1]: A note.\n";
    let document = parse(source);
    let content = document.paragraphs[0].content();
    assert_eq!(content[1], Span::new_footnote("1"));
    assert_eq!(content[1].style, InlineStyle::Footnote);
    assert_eq!(document.paragraphs[1], footnote("1", "A note."));
    assert_eq!(to_markdown(&document), source);

    // Without a footnote, this is just text.
    let document = parse("Text[^1].\n");
    assert_eq!(document.paragraphs, [text("Text[^1].")]);
    assert_eq!(parse(&to_markdown(&document)), document);
}

#[test]
fn markdown_roundtrips() {
    for source in [
        "[^long]: First.\n\n    Second.\n",
        "a[^my note]\n\n[^my note]: b\n",
        "a[^1][^2]\n\n[^1]: b\n[^2]: c[^1]\n",
        "a[^1]\n\n[^1]:\n    - b\n    - c\n\n    > d\n",
        "a[^1]\n\n[^1]: 1. b\n    2. c\n",
        "a[^1]\n\n[^1]:\n    ```rust\n    b\n\n      \n    c\n    ```\n\nd\n",
        "a[^1]\n\n[^1]: # b\n\n[^2]: ---\n\n[^3]: > c\n",
        "a[^1]\n\n[^1]: | a | b |\n    |---|---|\n    | c | d |\n",
        "a[^1]\n\n[^1]: <div>\n\n    b\n",
        "a[^1]\n\n[^1]: <https://example.com>\n",
        "a[^1]\n\n[^1]:\n\nb\n",
        "> a[^1]\n>\n> [^1]: b\n>\n>     c\n",
        "- a[^1]\n\n  [^1]: b\n\n      c\n- d\n",
        "- a\n\n[^1]: b\n\n- c\n",
        "Term[^1]\n: a\n\n[^1]: b\n",
        "| a[^1] |\n|---|\n| b |\n\n[^1]: c\n",
        "## *a[^1]*b\n\n[^1]: c\n",
    ] {
        let document = parse(source);
        let written = to_markdown(&document);
        assert_eq!(parse(&written), document, "{source}\n{written}");
        assert_eq!(to_markdown(&parse(&written)), written, "{source}");
    }
}

#[test]
fn task_items_have_no_footnotes() {
    let source =
        "- [ ] a[^1]\n\n  [^1]: b\n\n      c\n- [x] d\n  - [ ] e[^2]\n\n    [^2]: f\n\ng\n";
    let document = parse(source);
    let labels: Vec<_> = document
        .paragraphs
        .iter()
        .map(Paragraph::footnote_label)
        .collect();
    assert_eq!(labels, [None, Some("1"), Some("2"), None]);
    assert_eq!(document.paragraphs[0].checklist_items().len(), 2);
    assert_eq!(parse(&to_markdown(&document)), document);
    assert_eq!(splice_markdown(source, |_| {}), source);
    splice_markdown(source, |paragraphs| append(&mut paragraphs[3], "!"));
    splice_markdown(source, |paragraphs| {
        append(&mut paragraphs[1].children_mut()[0], "!");
    });
}

#[test]
fn labels_are_always_valid_markdown() {
    let document = Document::new().with_paragraphs(vec![
        Paragraph::new_text().with_content(vec![Span::new_footnote("a]b\n c")]),
        footnote("a]b\n c", "x"),
    ]);
    let markdown = to_markdown(&document);
    assert_eq!(markdown, "[^a-b  c]\n\n[^a-b  c]: x\n");
    let parsed = parse(&markdown);
    assert!(parsed.paragraphs[1].footnote_label().is_some());
    assert_eq!(
        parsed.paragraphs[0].content()[0].style,
        InlineStyle::Footnote
    );
}

#[test]
fn terminal_lists_footnotes_along_with_links() {
    let source = "One[^a] [two](https://example.com) three[^b] four[^A].\n\n\
        [^a]: See [this](https://example.org).\n[^b]: Text\n\n    More\n\n# Next\n\nFive[^b]\n";
    assert_eq!(
        render_ascii(source),
        "One¹ two² three³ four¹.\n\
         \n\
         ¹ See this⁴.\n\
         ² https://example.com\n\
         ³ Text\n  \n  More\n\
         ⁴ https://example.org\n\
         \n\
         \n\
         \u{20}                                 Next\n\
         \n\
         \n\
         \n\
         Five¹\n\
         \n\
         ¹ Text\n  \n  More\n"
    );
}

#[test]
fn terminal_keeps_numbers_apart() {
    let source = "a[^1][^2] [b](https://example.com)[^2]\n\n[^1]: c\n[^2]: d\n";
    let output = render_ascii(source);
    assert!(output.starts_with("a¹,² b³,²\n"), "{output}");

    let mut style = FormattingStyle::ascii();
    style.link_index_format = LinkIndexFormat::Bracketed;
    let output = render(source, style);
    assert!(output.starts_with("a[1][2] b[3][2]\n"), "{output}");
    assert!(
        output.ends_with("\n[1] c\n[2] d\n[3] https://example.com\n"),
        "{output}"
    );
}

#[test]
fn terminal_shows_footnotes_without_link_targets() {
    let mut style = FormattingStyle::ascii();
    style.link_footnotes = false;
    let source = "[a](https://example.com) b[^1]\n\n[^1]: c [d](https://example.org)\n";
    assert_eq!(render(source, style), "a b¹\n\n¹ c d\n");
}

#[test]
fn terminal_shows_every_footnote() {
    // A footnote can refer to itself, and there may be nothing that refers to it.
    let source = "a[^1]\n\n[^1]: b[^1][^2]\n[^2]: c\n[^3]: d[^4]\n[^4]: e\n[^5]:\n";
    assert_eq!(render_ascii(source), "a¹\n\n¹ b¹,²\n² c\n³ d⁴\n⁴ e\n⁵\n");
    assert_eq!(render_ascii("[^1]: a\n"), "\n¹ a\n");
    // The other way around, it's shown what is missing.
    let paragraph = Paragraph::new_text().with_content(vec![Span::new_footnote("x")]);
    let document = Document::new().with_paragraphs(vec![paragraph]);
    let output = to_string(|output| Formatter::new_ascii(output).write_document(&document));
    assert_eq!(output, "[x]\n");
}

#[test]
fn terminal_shows_footnotes_from_everywhere() {
    let source = "> [!NOTE]\n> a[^1]\n\n- b[^2]\n\n  [^2]: c\n\n> d\n>\n> [^1]: # e\n>\n>     f\n\n| g[^3] |\n|---|\n\n[^3]: h\n";
    let output = render_ascii(source);
    assert!(output.contains("| a¹ "), "{output}");
    assert!(output.contains(" • b²\n"), "{output}");
    assert!(output.contains("| g³ |"), "{output}");
    assert!(output.contains("\n² c\n³ h\n"), "{output}");
    assert_eq!(output.matches('e').count(), 2, "{output}");
}

#[test]
fn html() {
    let document = parse("a[^my note] b[^my note]\n\n[^my note]: *c*\n");
    let output = to_html(&document);
    assert_eq!(
        output,
        "<p>\n  a<sup><a class=\"footnote-ref\" href=\"#fn-my%20note\" id=\"fnref-my%20note\">my note</a></sup> \
         b<sup><a class=\"footnote-ref\" href=\"#fn-my%20note\">my note</a></sup>\n</p>\n\
         \n\
         <aside class=\"footnote\" id=\"fn-my%20note\" role=\"doc-footnote\">\n  \
         <p class=\"footnote-label\"><a href=\"#fnref-my%20note\">my note</a></p>\n  \
         <p><i>c</i></p>\n\
         </aside>\n"
    );
    assert_eq!(parse_html(&output), document);
}

#[test]
fn html_roundtrips() {
    for source in [
        "a[^1] **b[^2]**[^1]\n\n[^1]: c\n\n    - d\n\n    > e[^2]\n\n[^2]: f\n\ng\n",
        "a[^\"<&>%20]\n\n[^\"<&>%20]: b\n",
        "> a[^1]\n>\n> [^1]: b\n\n- c[^2]\n\n  [^2]: d\n",
        "[^1]:\n\na\n",
    ] {
        let document = parse(source);
        let output = to_html(&document);
        assert_eq!(parse_html(&output), document, "{output}");
    }
    // Case doesn't matter in labels, but it does in IDs.
    let output = to_html(&parse("a[^B]\n\n[^b]: c\n"));
    assert!(output.contains("href=\"#fn-b\""), "{output}");
    // Other elements with the same names stay what they were.
    let document = parse_html("<aside class=\"footnote\"><p>a</p></aside><p>b<sup>2</sup></p>");
    assert_eq!(document.paragraphs[0], text("a"));
    assert_eq!(document.paragraphs.len(), 2);
    let document = parse_html("<aside id=\"fn-1\" class=\"footnote\">a <b>b</b></aside><p>c</p>");
    assert_eq!(document.paragraphs[0].footnote_label(), Some("1"));
    assert_eq!(document.paragraphs[0].children()[0].content().len(), 2);
    assert_eq!(document.paragraphs[1], text("c"));
}

#[test]
fn asciidoc() {
    let source = "a footnote:[Note].\n\nb footnote:x[An *x*]\n\nc footnote:x[] footnote:[]] d\n";
    let document = parse_asciidoc(source);
    let content = document.paragraphs[0].content();
    assert_eq!(content[1], Span::new_footnote("1"));
    assert_eq!(document.paragraphs[2].content()[1], Span::new_footnote("x"));
    assert_eq!(document.paragraphs[3], footnote("1", "Note"));
    assert_eq!(document.paragraphs[4].footnote_label(), Some("x"));
    assert_eq!(document.paragraphs.len(), 5);
}

#[test]
fn asciidoc_roundtrips() {
    for source in [
        "a footnote:[Note].\n\nb footnote:x[An *x*]\n\nc footnote:x[]\n",
        "= Title footnote:[a]\n\n* b footnote:[c]\n",
        "a footnote:[See https://example.com[this], xref:b[that], and [this&#93;.]\n",
        "a footnote:[https://example.com]\n",
        "*a footnote:[b]*\n",
    ] {
        let document = parse_asciidoc(source);
        let written = to_asciidoc(&document);
        assert_eq!(parse_asciidoc(&written), document, "{written}");
    }
    // An ID that looks like a number doesn't get in the way of the others.
    let document = parse_asciidoc("a footnote:[b] footnote:1[c] footnote:[d]\n");
    let labels: Vec<_> = document.paragraphs[1..]
        .iter()
        .filter_map(Paragraph::footnote_label)
        .collect();
    assert_eq!(labels, ["2", "1", "3"]);
}

#[test]
fn markdown_to_asciidoc() {
    let source = "a[^1] b[^2] c[^my note]\n\nd[^2]\n\n[^1]: e\n[^2]: f\n\n    g\n\
        [^my note]: h ] i[^1]\n[^3]: Not used\n";
    let output = to_asciidoc(&parse(source));
    assert_eq!(
        output,
        "afootnote:[e] bfootnote:2[f g] cfootnote:my-note[h &#93; i (e)]\n\ndfootnote:2[]\n"
    );
    let document = parse_asciidoc(&output);
    assert_eq!(document.paragraphs.len(), 5);
    // Even an empty one stays a footnote.
    let document = parse_asciidoc(&to_asciidoc(&parse("a[^x]\n\n[^x]:\n")));
    assert_eq!(document.paragraphs[1].footnote_label(), Some("x"));
}

#[test]
fn asciidoc_footnotes_that_refer_to_each_other() {
    let references: String = (1..=30).map(|number| format!("[^{number}]")).collect();
    let mut source = format!("{references}\n\n");
    for number in 1..=30 {
        source += &format!("[^{number}]: note{number}. {references}\n");
    }
    let output = to_asciidoc(&parse(&source));
    // Each one is there once in every footnote.
    assert_eq!(output.matches("note7.").count(), 30);
}

#[test]
fn formats_without_footnotes() {
    let document = parse("a[^1]\n\n[^1]: b\n\n    c\n\n[^2]:\n    - d\n");
    let output = to_string(|output| ftml::write(output, &document));
    let expected = "<p>a[1]</p>\n\n<p>[1] b</p>\n\n<p>c</p>\n\n<p>[2]</p>\n\n\
        <ul>\n  <li>\n    <p>d</p>\n  </li>\n</ul>\n";
    assert_eq!(output, expected);
    let output = to_string(|output| gemini::write(output, &document));
    assert_eq!(output, "a[1]\n\n[1] b\n\nc\n\n[2]\n\n* d\n");
}

/// Edits a document and writes only what has changed.
fn splice_markdown(source: &str, edit: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let original = markdown::parse_with_source(Cursor::new(source)).expect("parse Markdown");
    let mut document = original.document().clone();
    edit(&mut document.paragraphs);
    let output = to_string(|output| markdown::write_spliced(output, &original, &document));
    assert_eq!(parse(&output), document, "{output}");
    output
}

fn append(paragraph: &mut Paragraph, text: &str) {
    let last = paragraph.content_mut().last_mut().expect("a span");
    last.text.push_str(text);
}

#[test]
fn splices_markdown() {
    let source = "*a*[^x] __b__\n\n[^x]:   __c__\n    d\n\n    <!-- e -->\n\n    * f\n    * g\n[^y]: h\n\nend\n";
    assert_eq!(splice_markdown(source, |_| {}), source);

    let output = splice_markdown(source, |paragraphs| {
        append(&mut paragraphs[2].children_mut()[0], "!")
    });
    assert_eq!(output, source.replace("h\n", "h!\n"));

    let output = splice_markdown(source, |paragraphs| {
        paragraphs[1].children_mut()[1].add_list_item(vec![text("new")]);
    });
    assert_eq!(output, source.replace("* g\n", "* g\n    * new\n"));

    let output = splice_markdown(source, |paragraphs| {
        paragraphs[2].add_child(text("i"));
        paragraphs[2].add_child(Paragraph::new_quote().with_children(vec![text("j")]));
    });
    assert_eq!(output, source.replace("h\n", "h\n\n    i\n\n    > j\n"));

    let output = splice_markdown(source, |paragraphs| {
        paragraphs[3].content_mut().push(Span::new_footnote("z"));
        paragraphs.push(footnote("z", "k"));
    });
    assert_eq!(output, source.replace("end\n", "end[^z]\n\n[^z]: k\n"));

    // Something that isn't text at the start of a footnote is written anew.
    let source = "a[^1]\n\n[^1]: - b\n      - c\n";
    splice_markdown(source, |paragraphs| {
        paragraphs[1].children_mut()[0].add_list_item(vec![text("d")]);
    });
    // Indented code depends on what is in front of it.
    let source = "a[^1]\n\n[^1]: b\n\n        c\n\n    d\n";
    splice_markdown(source, |paragraphs| {
        append(&mut paragraphs[1].children_mut()[2], "!")
    });
}

#[test]
fn splices_html() {
    let source = "<P>a<sup><a class=footnote-ref href=\"#fn-1\">1</a></sup></P>\n\
        <aside id=\"fn-1\" class=\"footnote x\">\n<p class=\"footnote-label\">1</p>\n<p id=\"b\">b</p>\n</aside>\n<p>c</p>\n";
    let original = html::parse_with_source(Cursor::new(source)).expect("parse HTML");
    let splice = |edit: &dyn Fn(&mut Vec<Paragraph>)| {
        let mut document = original.document().clone();
        edit(&mut document.paragraphs);
        let output = to_string(|output| html::write_spliced(output, &original, &document));
        assert_eq!(parse_html(&output), document, "{output}");
        output
    };
    assert_eq!(splice(&|_| {}), source);
    let output = splice(&|paragraphs| append(&mut paragraphs[1].children_mut()[0], "!"));
    assert_eq!(output, source.replace(">b<", ">b!<"));
    let output = splice(&|paragraphs| paragraphs[1] = footnote("2", "b"));
    assert!(output.contains("id=\"fn-2\""), "{output}");
}

#[test]
fn splices_asciidoc() {
    let source = "= T\n\n[.lead]\na footnote:[ b ] __c__\n\n// d\ne footnote:x[f] g\n\n* h footnote:x[]\n* i\n";
    let original = asciidoc::parse_with_source(Cursor::new(source)).expect("parse AsciiDoc");
    let splice = |edit: &dyn Fn(&mut Vec<Paragraph>)| {
        let mut document = original.document().clone();
        edit(&mut document.paragraphs);
        to_string(|output| asciidoc::write_spliced(output, &original, &document))
    };
    assert_eq!(splice(&|_| {}), source);
    assert_eq!(original.document().paragraphs.len(), 6);

    let output = splice(&|paragraphs| append(&mut paragraphs[5].children_mut()[0], "!"));
    assert_eq!(output, source.replace("x[f]", "x[f!]"));

    let output = splice(&|paragraphs| append(&mut paragraphs[2], "!"));
    assert_eq!(output, source.replace("] g", "] g!"));

    // The first one that is left has to have the text.
    let output = splice(&|paragraphs| {
        paragraphs.remove(2);
    });
    assert!(output.contains("* h footnote:x[f]\n* i\n"), "{output}");

    let output = splice(&|paragraphs| {
        paragraphs[2].content_mut().push(Span::new_footnote("new"));
        paragraphs.push(footnote("new", "j"));
    });
    assert_eq!(output, source.replace("] g", "] gfootnote:new[j]"));
}
