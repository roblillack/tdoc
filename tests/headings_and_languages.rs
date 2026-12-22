//! All six levels of headings, and the language of code blocks.

use std::io::Cursor;
use tdoc::{ftml, gemini, html, markdown, Document, Paragraph, Span};

fn from_markdown(source: &str) -> Document {
    markdown::parse(Cursor::new(source)).unwrap()
}

fn to_markdown(document: &Document) -> String {
    let mut output = Vec::new();
    markdown::write(&mut output, document).unwrap();
    String::from_utf8(output).unwrap()
}

fn from_html(source: &str) -> Document {
    html::parse(Cursor::new(source)).unwrap()
}

fn to_html(document: &Document) -> String {
    ftml::Writer::new_html().write_to_string(document).unwrap()
}

fn code(language: Option<&str>, text: &str) -> Paragraph {
    Paragraph::new_code_block()
        .with_language(language)
        .with_content(vec![Span::new_text(text)])
}

fn document(paragraph: Paragraph) -> Document {
    Document::new().with_paragraphs(vec![paragraph])
}

#[test]
fn all_levels_are_read_and_written() {
    for level in 1..=6u8 {
        let heading = Paragraph::new_header(level).with_content(vec![Span::new_text("Title")]);
        assert_eq!(heading.heading_level(), Some(level));

        let source = format!("{} Title\n", "#".repeat(level.into()));
        assert_eq!(from_markdown(&source), document(heading.clone()));
        assert_eq!(to_markdown(&document(heading.clone())), source);

        let source = format!("<h{level}>Title</h{level}>\n");
        assert_eq!(from_html(&source), document(heading.clone()));
        assert_eq!(to_html(&document(heading)), source);
    }
}

#[test]
fn formats_with_three_levels_use_the_last_one() {
    let heading = Paragraph::new_header(5).with_content(vec![Span::new_text("Title")]);
    let document = document(heading);

    let text = ftml::Writer::new().write_to_string(&document).unwrap();
    assert_eq!(text, "<h3>Title</h3>\n");

    let mut output = Vec::new();
    gemini::write(&mut output, &document).unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "### Title\n");
}

#[test]
fn languages_are_read_and_written() {
    for language in ["rust", "rust,ignore", "sh title=\"A b\"", "c++"] {
        let source = format!("```{language}\nlet a;\n```\n");
        let parsed = from_markdown(&source);
        assert_eq!(parsed.paragraphs, [code(Some(language), "let a;")]);
        assert_eq!(to_markdown(&parsed), source);
    }
    assert_eq!(
        from_markdown("```\na\n```\n").paragraphs[0].language(),
        None
    );
    assert_eq!(from_markdown("    a\n").paragraphs[0].language(), None);
}

#[test]
fn a_language_with_backticks_gets_another_fence() {
    let block = document(code(Some("a`b"), "~~~\nx"));
    let source = to_markdown(&block);
    assert_eq!(source, "~~~~a`b\n~~~\nx\n~~~~\n");
    assert_eq!(from_markdown(&source), block);
}

#[test]
fn languages_are_classes_in_html() {
    for source in [
        "<pre><code class=\"language-rust\">let a;\n</code></pre>",
        "<pre><code class=\"hl language-rust x\">let a;\n</code></pre>",
        "<pre class='language-rust'>let a;</pre>",
        "<pre>\n<CODE class=language-rust>let a;</CODE></pre>",
    ] {
        let parsed = from_html(source);
        assert_eq!(parsed.paragraphs[0].language(), Some("rust"), "{source}");
    }
    for source in ["<pre>a</pre>", "<pre>class=\"language-a\"</pre>"] {
        assert_eq!(from_html(source).paragraphs[0].language(), None);
    }

    let block = document(code(Some("rust,ignore"), "a < b"));
    let source = to_html(&block);
    let expected = "<pre><code class=\"language-rust\">a &lt; b\n</code></pre>\n";
    assert_eq!(source, expected);
    assert_eq!(from_html(&source).paragraphs[0].language(), Some("rust"));

    let text = ftml::Writer::new().write_to_string(&block).unwrap();
    assert_eq!(text, "<pre>\na &lt; b\n</pre>\n");
}

type Change = fn(&mut Vec<Paragraph>);

fn edit_markdown(source: &str, change: Change) -> String {
    let original = markdown::parse_with_source(Cursor::new(source)).unwrap();
    let mut document = original.document().clone();
    change(&mut document.paragraphs);
    let mut output = Vec::new();
    markdown::write_spliced(&mut output, &original, &document).unwrap();
    String::from_utf8(output).unwrap()
}

fn edit_html(source: &str, change: Change) -> String {
    let original = html::parse_with_source(Cursor::new(source)).unwrap();
    let mut document = original.document().clone();
    change(&mut document.paragraphs);
    let mut output = Vec::new();
    html::write_spliced(&mut output, &original, &document).unwrap();
    String::from_utf8(output).unwrap()
}

fn set_language(paragraphs: &mut [Paragraph], language: Option<&str>) {
    paragraphs[0] = paragraphs[0].clone().with_language(language);
}

const TO_PYTHON: Change = |p| set_language(p, Some("python"));
const TO_NONE: Change = |p| set_language(p, None);
const NEW_TEXT: Change = |p| p[0].content_mut()[0].text = "b".to_string();

#[test]
fn changing_a_language_keeps_the_fence() {
    let source = "~~~~ rust {.x}\na\n~~~~\n\n*Text*\n";
    let edited = edit_markdown(source, TO_PYTHON);
    assert_eq!(edited, "~~~~python\na\n~~~~\n\n*Text*\n");
    let edited = edit_markdown(source, TO_NONE);
    assert_eq!(edited, "~~~~\na\n~~~~\n\n*Text*\n");
    let edited = edit_markdown(source, NEW_TEXT);
    assert_eq!(edited, "~~~~ rust {.x}\nb\n~~~~\n\n*Text*\n");

    let edited = edit_markdown("```\na\n```\n", TO_PYTHON);
    assert_eq!(edited, "```python\na\n```\n");
    let edited = edit_markdown("    a\n", TO_PYTHON);
    assert_eq!(edited, "```python\na\n```\n");
    let edited = edit_markdown("```\na\n```\n", |p| set_language(p, Some("a`b")));
    assert_eq!(edited, "~~~a`b\na\n~~~\n");
}

#[test]
fn changing_a_language_keeps_the_other_attributes() {
    let source = "<pre id=\"x\"><code class=\"hl language-rust\">a\n</code></pre>\n";
    let edited = edit_html(source, TO_PYTHON);
    assert_eq!(edited, source.replace("rust", "python"));
    let edited = edit_html(source, TO_NONE);
    assert_eq!(edited, source.replace(" language-rust", ""));
    let edited = edit_html(source, NEW_TEXT);
    assert_eq!(edited, source.replace(">a", ">b"));

    let edited = edit_html("<pre class=\"language-rust\">a</pre>\n", TO_PYTHON);
    assert_eq!(edited, "<pre class=\"language-python\">a</pre>\n");
    let edited = edit_html("<pre class=\"language-rust\">a</pre>\n", TO_NONE);
    assert_eq!(edited, "<pre>a</pre>\n");
    let edited = edit_html("<pre id=\"x\">a</pre>\n", TO_PYTHON);
    let expected = "<pre id=\"x\"><code class=\"language-python\">a</code></pre>\n";
    assert_eq!(edited, expected);
    let edited = edit_html("<pre><code class=\"hl\">a</code></pre>\n", TO_PYTHON);
    let expected = "<pre><code class=\"language-python hl\">a</code></pre>\n";
    assert_eq!(edited, expected);
}

#[test]
fn changing_the_level_changes_nothing_else() {
    let change: Change = |p| p[0] = Paragraph::new_header4().with_content(p[0].content().to_vec());
    for marker in ["##", "######"] {
        let edited = edit_markdown(&format!("{marker} Title\n\nText *below*.\n"), change);
        assert_eq!(edited, "#### Title\n\nText *below*.\n");
    }
    // Text directly below a heading stays there if only the text changes.
    let edited = edit_markdown("###### Title\nText *below*.\n", NEW_TEXT);
    assert_eq!(edited, "###### b\nText *below*.\n");
}
