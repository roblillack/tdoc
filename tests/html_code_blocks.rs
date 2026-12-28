use std::io::Cursor;
use tdoc::{ftml, html, Document, Paragraph, Span};

fn code(text: &str) -> Document {
    let content = match text {
        "" => Vec::new(),
        text => vec![Span::new_text(text)],
    };
    Document::new().with_paragraphs(vec![Paragraph::new_code_block().with_content(content)])
}

fn from_html(source: &str) -> Document {
    html::parse(Cursor::new(source)).unwrap()
}

fn to_html(document: &Document) -> String {
    let mut output = Vec::new();
    html::write(&mut output, document).unwrap();
    String::from_utf8(output).unwrap()
}

fn edit(source: &str, text: &str) -> String {
    let original = html::parse_with_source(Cursor::new(source)).unwrap();
    let mut document = original.document().clone();
    let language = document.paragraphs[0].language().map(str::to_string);
    document.paragraphs = code(text).paragraphs;
    document.paragraphs[0] = document.paragraphs[0]
        .clone()
        .with_language(language.as_deref());
    let mut output = Vec::new();
    html::write_spliced(&mut output, &original, &document).unwrap();
    String::from_utf8(output).unwrap()
}

const TEXTS: [&str; 8] = [
    "",
    "\n",
    "a",
    "a\n\nb",
    "\na",
    "a\n",
    "\n\na\n\n",
    "  a < b\n",
];

#[test]
fn line_breaks_next_to_the_tags_are_not_part_of_the_text() {
    for (source, expected) in [
        ("<pre>a</pre>", "a"),
        ("<pre>\na\n</pre>", "a"),
        ("<pre>\r\na\r\n</pre>", "a"),
        ("<pre class=\"x\">\n\na\n\n</pre>", "\na\n"),
        ("<pre>\n  a\n</pre>", "  a"),
        ("<pre><code>a\n</code></pre>", "a"),
        ("<pre>\n<code>a\n</code></pre>", "a"),
        // Browsers only ignore the one that directly follows `<pre>`.
        ("<pre><code>\na\n</code></pre>", "\na"),
        ("<pre>\n</pre>", ""),
        ("<pre>\n\n</pre>", ""),
    ] {
        assert_eq!(from_html(source), code(expected), "{source:?}");
    }
    assert!(from_html("<pre></pre>").paragraphs.is_empty());
}

#[test]
fn code_survives_a_roundtrip() {
    for text in TEXTS {
        let document = code(text);
        let source = to_html(&document);
        assert_eq!(from_html(&source), document, "{source:?}");

        // FTML ignores text that consists of nothing but whitespace.
        if text != "\n" {
            let source = ftml::Writer::new().write_to_string(&document).unwrap();
            let parsed = ftml::parse(Cursor::new(&source)).unwrap();
            assert_eq!(parsed, document, "{source:?}");
        }

        let mut document = document;
        document.paragraphs[0] = document.paragraphs[0].clone().with_language(Some("rust"));
        let source = to_html(&document);
        assert_eq!(from_html(&source), document, "{source:?}");
    }
}

#[test]
fn edited_code_survives_a_roundtrip() {
    for source in [
        "<pre>x</pre>\n",
        "<pre>\nx\n</pre>\n",
        "<pre><code>x</code></pre>\n",
        "<pre><code class=\"language-rust\">x\n</code></pre>\n",
    ] {
        // Empty blocks are removed when writing an edited file.
        for text in TEXTS.into_iter().filter(|text| !text.is_empty()) {
            let edited = edit(source, text);
            let parsed = from_html(&edited);
            let expected = code(text).paragraphs[0].content().to_vec();
            assert_eq!(parsed.paragraphs[0].content(), expected, "{edited:?}");
        }
    }
}

#[test]
fn editing_code_keeps_the_line_breaks_next_to_the_tags() {
    let source = "<pre id=\"x\">\na\n</pre>\n";
    assert_eq!(edit(source, "a"), source);
    assert_eq!(edit(source, "b"), source.replace("\na", "\nb"));
}
