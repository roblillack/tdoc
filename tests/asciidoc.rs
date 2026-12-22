use std::io::Cursor;

use tdoc::{
    asciidoc, doc, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, SourceFormat,
    Span, TableCell, TableRow,
};

mod ftml_roundtrips;
use ftml_roundtrips::{collect_ftml_fixtures, load_ftml_document};

fn parse(source: &str) -> Document {
    asciidoc::parse(Cursor::new(source)).expect("parse AsciiDoc")
}

fn write(document: &Document) -> String {
    let mut output = Vec::new();
    asciidoc::write(&mut output, document).expect("write AsciiDoc");
    String::from_utf8(output).expect("UTF-8 output")
}

/// Brings spans into the form the parser returns them in: neighboring texts are
/// merged, and apostrophes are typographic.
fn normalize_spans(spans: &mut Vec<Span>) {
    let mut result: Vec<Span> = Vec::new();
    for mut span in spans.drain(..) {
        if !span.text.is_empty() && !span.children.is_empty() || span.style != InlineStyle::None {
            let text = std::mem::take(&mut span.text);
            if !text.is_empty() {
                span.children.insert(0, Span::new_text(text));
            }
        }
        span.text = span.text.replace('\'', "’");
        normalize_spans(&mut span.children);
        match result.last_mut() {
            Some(last)
                if last.style == span.style
                    && last.link_target.is_none()
                    && last.raw.is_none()
                    && span.raw.is_none()
                    && span.style != InlineStyle::Code =>
            {
                last.text.push_str(&span.text);
                last.children.append(&mut span.children);
                normalize_spans(&mut last.children);
            }
            _ => result.push(span),
        }
    }
    *spans = result;
}

fn normalize(paragraphs: &mut [Paragraph]) {
    for paragraph in paragraphs {
        match paragraph {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content } => {
                normalize_spans(content);
                // Whitespace at the end of a line is not significant.
                if let Some(last) = content.last_mut() {
                    last.text = last.text.trim_end_matches(' ').to_string();
                }
                content.retain(|span| span.has_content() || span.link_target.is_some());
            }
            Paragraph::CodeBlock { content, .. } => {
                normalize_spans(content);
                if let Some(last) = content.last_mut() {
                    last.text = last.text.trim_end_matches('\n').to_string();
                }
            }
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                entries.iter_mut().for_each(|entry| normalize(entry))
            }
            Paragraph::Quote { children } => normalize(children),
            Paragraph::Checklist { items } => normalize_checklist(items),
            Paragraph::Table { rows } => rows
                .iter_mut()
                .flat_map(|row| &mut row.cells)
                .for_each(|cell| normalize_spans(&mut cell.content)),
            Paragraph::DefinitionList { items } => {
                for item in items {
                    item.terms.iter_mut().for_each(normalize_spans);
                    normalize(&mut item.definition);
                }
            }
            Paragraph::HorizontalRule => {}
        }
    }
}

fn normalize_checklist(items: &mut [ChecklistItem]) {
    for item in items {
        normalize_spans(&mut item.content);
        normalize_checklist(&mut item.children);
    }
}

#[track_caller]
fn assert_roundtrip(document: &Document, name: &str) {
    let source = write(document);
    let mut expected = document.clone();
    let mut actual = parse(&source);
    normalize(&mut expected.paragraphs);
    normalize(&mut actual.paragraphs);
    for (idx, (actual, expected)) in actual
        .paragraphs
        .iter()
        .zip(&expected.paragraphs)
        .enumerate()
    {
        let context = write(&Document::new().with_paragraphs(vec![expected.clone()]));
        assert_eq!(actual, expected, "{name}, paragraph {idx}:\n{context}");
    }
    assert_eq!(actual, expected, "{name}:\n{source}");
}

fn text(content: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(content)])
}

fn styled(style: InlineStyle, content: &str) -> Span {
    Span::new_styled(style).with_children(vec![Span::new_text(content)])
}

fn link(target: &str, content: &str) -> Span {
    let span = Span::new_styled(InlineStyle::Link).with_link_target(target);
    if content.is_empty() {
        span
    } else {
        span.with_children(vec![Span::new_text(content)])
    }
}

#[test]
fn roundtrips_ftml_documents() {
    let fixtures = collect_ftml_fixtures();
    assert!(!fixtures.is_empty());
    for path in fixtures {
        if let Some(document) = load_ftml_document(&path) {
            assert_roundtrip(&document, &path.display().to_string());
        }
    }
}

#[test]
fn roundtrips_asciidoc_documents() {
    let mut files: Vec<_> = std::fs::read_dir("tests/data/asciidoc")
        .expect("test files")
        .map(|entry| entry.expect("test file").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "adoc"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let source = std::fs::read_to_string(&path).expect("read test file");
        assert_roundtrip(&parse(&source), &path.display().to_string());
    }
}

#[test]
fn roundtrips_nested_blocks() {
    let mut document = doc! {
        h1 { "Title" }
        h1 { "Another" }
        ul {
            li {
                p { "One" }
                ul { li { p { "Two" } ol { li { p { "Three" } } } } }
                p { "Attached to one" }
                ol { li { p { "First" } code { "code\n\nmore" } } }
                quote { p { "Quote" } quote { p { "Inner" } } ul { li { p { "In quote" } } } }
                h2 { "Heading" }
                p { "End" }
            }
            li { code { "Only code" } p { "Text" } }
            li { ul { li { p { "Only a list" } } } }
        }
        ul { li { p { "Another list" } } }
        ol { li { p { "And one more" } } }
        p { "Text" }
        hr {}
        h3 { "Heading" }
        quote { h2 { "In quote" } p { "Text" } }
        p { }
        p { "End" }
    };
    let mut parent = ChecklistItem::new(false).with_content(vec![Span::new_text("Parent")]);
    parent
        .children
        .push(ChecklistItem::new(true).with_content(vec![Span::new_text("Child")]));
    document
        .paragraphs
        .push(Paragraph::new_checklist().with_checklist_items(vec![parent]));
    assert_roundtrip(&document, "nested blocks");
}

#[test]
fn roundtrips_definition_lists() {
    let term = |name: &str| vec![Span::new_text(name)];
    let inner = Paragraph::DefinitionList {
        items: vec![DefinitionItem::new()
            .with_terms(vec![term("Inner")])
            .with_definition(vec![text("Definition")])],
    };
    let list = Paragraph::DefinitionList {
        items: vec![
            DefinitionItem::new()
                .with_terms(vec![term("One"), term("a::b:: c")])
                .with_definition(vec![text("Shared"), text("More")]),
            DefinitionItem::new()
                .with_terms(vec![term("Nested")])
                .with_definition(vec![text("Text"), inner, text("After")]),
            DefinitionItem::new()
                .with_terms(vec![term("List")])
                .with_definition(vec![
                    Paragraph::new_unordered_list().with_entries(vec![vec![text("x")]])
                ]),
            DefinitionItem::new().with_terms(vec![term("Without definition")]),
        ],
    };
    assert_roundtrip(
        &Document::new().with_paragraphs(vec![list, text("Text")]),
        "definition list",
    );
}

#[test]
fn roundtrips_tables() {
    let row = |cells: &[(bool, &str)]| {
        let cells = cells
            .iter()
            .map(|(is_header, content)| {
                let content = match *content {
                    "" => Vec::new(),
                    content => vec![Span::new_text(content)],
                };
                TableCell::new(*is_header).with_content(content)
            })
            .collect();
        TableRow::new().with_cells(cells)
    };
    let tables = [
        vec![
            row(&[(true, "A"), (true, "B")]),
            row(&[(true, "x"), (false, "a|b")]),
            row(&[(false, ""), (false, "two\nlines")]),
        ],
        vec![row(&[(false, "Single")]), row(&[(false, "column")])],
        vec![
            row(&[(false, "a"), (true, "b")]),
            row(&[(false, "2+"), (false, "3")]),
        ],
    ];
    for rows in tables {
        let table = Paragraph::Table { rows };
        assert_roundtrip(&Document::new().with_paragraphs(vec![table]), "table");
    }
}

#[test]
fn text_is_not_mistaken_for_markup() {
    let texts = [
        "* a",
        "- a",
        ". a",
        "1. a",
        "a. b",
        "iv) a",
        "== a",
        "# a",
        "> a",
        "<1> a",
        ".Title",
        "[source]",
        "[x] a",
        "// a",
        "////",
        "----",
        "--",
        "====",
        "|===",
        "'''",
        "<<<",
        "```",
        "+",
        "____",
        "....",
        ":name: value",
        "NOTE: a",
        "a:: b",
        "a::",
        "a;; b",
        " indented",
        "*a* _b_ `c` #d# ^e^ ~f~ +g+",
        "**a**b",
        "a_b_c",
        "__init__",
        "2 * 3 * 4",
        "C++ and C++",
        "a -- b",
        "a--b",
        "a...",
        "a....",
        "(C) (R) (TM)",
        "-> => <- <=",
        "&amp; &#42; &",
        "{name} {a",
        "https://example.com",
        "me@example.com",
        "link:a[b]",
        "image::a[]",
        "include::a[]",
        "ifdef::a[]",
        "<<a>>",
        "((a)) (((b)))",
        "[[a]] [[[b]]]",
        "\\*a* \\ \\\\ C:\\a",
        "a +",
        "a +\nb",
        "a\n* b\n\nc",
        "a\n",
        "\na",
        "\"`a`\" '`b`'",
        "[.a]#b#",
        "stem:[a]",
        "footnote:[a]",
        "pass:[a]",
        "+++a+++ ++b++ $$c$$",
        "a | b",
        "%a% !b! ,===",
        "tab\ta  b",
    ];
    for content in texts {
        assert_roundtrip(
            &Document::new().with_paragraphs(vec![text(content)]),
            content,
        );
        let item = vec![vec![text(content)], vec![text("x"), text(content)]];
        let list = Paragraph::new_unordered_list().with_entries(item);
        assert_roundtrip(&Document::new().with_paragraphs(vec![list]), content);
        let bold = Paragraph::new_text().with_content(vec![
            Span::new_text("x"),
            styled(InlineStyle::Bold, content),
            Span::new_text("y"),
        ]);
        assert_roundtrip(&Document::new().with_paragraphs(vec![bold]), content);
        let code = Paragraph::new_code_block().with_content(vec![Span::new_text(content.trim())]);
        assert_roundtrip(&Document::new().with_paragraphs(vec![code]), content);
        if !content.contains('\n') {
            let content = vec![styled(InlineStyle::Code, content)];
            let code = Paragraph::new_text().with_content(content);
            assert_roundtrip(&Document::new().with_paragraphs(vec![code]), "code");
        }
    }
}

#[test]
fn roundtrips_styles_around_links_and_code() {
    let url = || link("https://example.com/a", "");
    let wrap = |style, children| Span::new_styled(style).with_children(children);
    let italic_x = styled(InlineStyle::Italic, "x");
    let paragraphs = [
        vec![wrap(InlineStyle::Bold, vec![url()])],
        vec![wrap(InlineStyle::Code, vec![url()]), Span::new_text(".")],
        vec![wrap(
            InlineStyle::Code,
            vec![Span::new_text("a*"), italic_x],
        )],
        vec![styled(InlineStyle::Code, "one\ntwo")],
        vec![
            Span::new_text("\""),
            styled(InlineStyle::Code, "x"),
            Span::new_text("\""),
        ],
        vec![link("other.adoc", "other.adoc")],
    ];
    for content in paragraphs {
        let paragraph = Paragraph::new_text().with_content(content);
        assert_roundtrip(&Document::new().with_paragraphs(vec![paragraph]), "styles");
    }
}

#[test]
fn reads_and_writes_all_heading_levels() {
    let source = "= One\n\n== Two\n\n=== Three\n\n==== Four\n\n===== Five\n\n====== Six\n";
    let document = parse(source);
    let levels: Vec<_> = document
        .paragraphs
        .iter()
        .map(Paragraph::heading_level)
        .collect();
    assert_eq!(levels, (1..=6).map(Some).collect::<Vec<_>>());
    assert_roundtrip(&document, "headings");

    let mut output = Vec::new();
    tdoc::asciidoc::write(&mut output, &document).expect("write");
    assert_eq!(String::from_utf8(output).expect("UTF-8"), source);
}

/// Each case is AsciiDoc and the FTML it's equivalent to.
#[test]
fn maps_elements_to_the_document_model() {
    let cases = [
        ("a\nb +\nc", "<p>a b<br />c</p>"),
        (".Title\nText", "<p><b>Title</b></p><p>Text</p>"),
        (
            "NOTE: Text",
            "<blockquote><p><b>Note:</b> Text</p></blockquote>",
        ),
        (
            "[TIP]\n====\nText\n====",
            "<blockquote><p><b>Tip</b></p><p>Text</p></blockquote>",
        ),
        ("--\nText\n--", "<p>Text</p>"),
        ("****\nText\n****", "<blockquote><p>Text</p></blockquote>"),
        (
            "[quote,Bob,Book]\nText",
            "<blockquote><p>Text</p><p>— Bob, Book</p></blockquote>",
        ),
        (
            "[verse]\none\ntwo",
            "<blockquote><p>one<br />two</p></blockquote>",
        ),
        ("////\nText\n////\n\n// Text\n\nEnd", "<p>End</p>"),
        ("a (C) b... c -- d", "<p>a © b… c — d</p>"),
        ("\"`a`\" '`b`'", "<p>“a” ‘b’</p>"),
        (":x: y\n\n{x} C{pp}", "<p>y C++</p>"),
        ("#a#, [.underline]#b#", "<p><mark>a</mark>, <u>b</u></p>"),
        ("[.line-through]#c# x^2^", "<p><s>c</s> x2</p>"),
        (
            "https://a.b/?c&d[x], me@a.org",
            "<p><a href=\"https://a.b/?c&amp;d\">x</a>, <a href=\"mailto:me@a.org\">me@a.org</a></p>",
        ),
        (
            "== One\n\n<<_one>>, xref:o.adoc#p[T]",
            "<h2>One</h2><p><a href=\"#_one\">One</a>, <a href=\"o.adoc#p\">T</a></p>",
        ),
        (
            "image::a.png[Alt]\n\nimage:b.png[]",
            "<p><a href=\"a.png\">Alt</a></p><p><a href=\"b.png\">b</a></p>",
        ),
        ("a footnote:[Note].", "<p>a [1: Note].</p>"),
        ("++++\n<p>a <b>b</b></p>\n++++", "<p>a <b>b</b></p>"),
        (
            "----\na // <1>\n----\n<1> One",
            "<pre>a // &lt;1&gt;</pre><ol><li><p>One</p></li></ol>",
        ),
        (
            "* a\n* [x] b",
            "<ul><li><p>a</p></li><li><p>[x] b</p></li></ul>",
        ),
        ("include::a.txt[]", "<p><a href=\"a.txt\">a.txt</a></p>"),
        ("a\r\nb\r\n\r\nc\r\n", "<p>a b</p><p>c</p>"),
    ];
    for (source, expected) in cases {
        let expected = tdoc::ftml::parse(Cursor::new(expected)).expect(expected);
        let mut actual = parse(source).paragraphs;
        let mut expected = expected.paragraphs;
        remove_sources(&mut actual);
        normalize(&mut actual);
        normalize(&mut expected);
        assert_eq!(actual, expected, "{source}");
    }
}

fn remove_sources(paragraphs: &mut [Paragraph]) {
    fn from_spans(spans: &mut [Span]) {
        for span in spans {
            span.raw = None;
            // Containers without a style only exist for their source.
            if span.style == InlineStyle::None && !span.children.is_empty() {
                span.text = span.children.drain(..).map(|child| child.text).collect();
            }
            from_spans(&mut span.children);
        }
    }
    for paragraph in paragraphs {
        if let Paragraph::Text { content } = paragraph {
            from_spans(content);
        }
    }
}

#[test]
fn keeps_the_source_of_unknown_markup() {
    let source =
        "image::a.png[Alt,100]\n\nx^2^ image:b.png[] a footnote:[*b*] [[c]]((d)) stem:[x^2]\n";
    let document = parse(source);
    let raw = document.paragraphs[0].content()[0].raw_source(SourceFormat::AsciiDoc);
    assert_eq!(raw, Some("image::a.png[Alt,100]"));
    assert_eq!(write(&document), source);

    // The value of the attribute is not part of the document.
    let document = parse("Text\n\n:dir: images\n\nimage:{dir}/a.png[A]\n");
    assert_eq!(write(&document), "Text\n\nlink:images/a.png[A]\n");
}

#[test]
fn header_attributes_are_metadata() {
    let source = "= Title\nJane Doe <jane@example.com>\nv1.0, 2026-01-02\n:lang: en\n:toc:\n:!sectids:\n:x: a \\{b}\n\nText\n";
    let document = parse(source);
    let metadata = document.metadata.as_ref().unwrap();
    let get = |name: &str| metadata.get(name).unwrap();
    assert_eq!(get("author").as_str(), Some("Jane Doe"));
    assert_eq!(get("email").as_str(), Some("jane@example.com"));
    assert_eq!(get("revnumber").as_str(), Some("1.0"));
    assert_eq!(get("lang").as_str(), Some("en"));
    assert_eq!(get("toc").as_bool(), Some(true));
    assert_eq!(get("sectids").as_bool(), Some(false));
    assert_eq!(get("x").as_str(), Some("a {b}"));

    let mut actual = parse(&write(&document));
    actual.metadata.as_mut().unwrap().sort_keys();
    let mut expected = document.clone();
    expected.metadata.as_mut().unwrap().sort_keys();
    assert_eq!(actual, expected);
}

#[test]
fn several_authors_stay_a_list() {
    let from_line = parse("= Title\nJane Doe; John Doe\n\nText\n");
    let output = write(&from_line);
    assert_eq!(output, "= Title\n:authors: Jane Doe; John Doe\n\nText\n");
    assert_eq!(parse(&output), from_line);
}

#[test]
fn code_in_cells_stays_indented() {
    let document = Document::new().with_paragraphs(vec![Paragraph::new_table().with_rows(vec![
        TableRow::new().with_cells(vec![
            TableCell::new_data().with_content(vec![Span::new_text("a")]),
            TableCell::new_data().with_content(vec![Span::new_text("  indented")]),
        ]),
    ])]);
    assert_roundtrip(&document, "indented cell");
}

#[test]
fn cells_that_span_others_are_filled_up() {
    let document = parse("|===\n2+|a .2+|b\n|c |d\n|===\n");
    let Paragraph::Table { rows } = &document.paragraphs[0] else {
        panic!("not a table: {document:?}");
    };
    let texts: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let text = |cell: &TableCell| cell.content.iter().map(|s| s.text.as_str()).collect();
            row.cells.iter().map(text).collect()
        })
        .collect();
    assert_eq!(texts, [["a", "", "b"], ["c", "d", ""]]);
}

#[test]
fn roundtrips_links() {
    let links = [
        ("https://example.com", ""),
        ("https://example.com", "Text, a=b"),
        ("https://example.com/a_b?c=d&e=f#g", "[x] ^"),
        ("https://example.com/__a__/--b/c...d*e*", "*x*"),
        ("https://example.com/a[b]c d", "x"),
        ("https://example.com/.", ""),
        ("mailto:me@example.com", "me@example.com"),
        ("mailto:me@example.com", "Me"),
        ("other.adoc#part", "Other"),
        ("other.html", "Other"),
        ("#_section", "Section"),
        ("gemini://example.com/", "x"),
    ];
    for (target, content) in links {
        // Spaces are not allowed in there.
        let target = target.replace(' ', "%20");
        for (before, after) in [("", ""), ("a ", " b"), ("a", "b"), ("(", ").")] {
            let mut spans = vec![Span::new_text(before)];
            spans.push(link(&target, content));
            spans.push(Span::new_text(after));
            spans.retain(Span::has_content_or_target);
            let paragraph = Paragraph::new_text().with_content(spans);
            assert_roundtrip(&Document::new().with_paragraphs(vec![paragraph]), &target);
        }
    }
}

trait HasContentOrTarget {
    fn has_content_or_target(&self) -> bool;
}

impl HasContentOrTarget for Span {
    fn has_content_or_target(&self) -> bool {
        self.has_content() || self.link_target.is_some()
    }
}

/// Puts random pieces of markup next to each other.
#[test]
fn roundtrips_random_paragraphs() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % limit
    };
    let pieces = [
        "a",
        "b c",
        " ",
        "*",
        "_",
        "`",
        "#",
        "+",
        "^",
        "~",
        "-",
        "--",
        "...",
        "(",
        "[",
        "]",
        "{x}",
        "\\",
        ":",
        "::",
        ";",
        "<",
        ">",
        "=",
        "'",
        "\"",
        "&",
        "1",
        ".",
        ",",
        "|",
        "https://x.y",
        "@",
        "\n",
        "é",
    ];
    let styles = [
        InlineStyle::Bold,
        InlineStyle::Italic,
        InlineStyle::Code,
        InlineStyle::Highlight,
        InlineStyle::Underline,
        InlineStyle::Strike,
        InlineStyle::Link,
    ];
    let mut failures = Vec::new();
    for _ in 0..3000 {
        let mut spans = Vec::new();
        for _ in 0..1 + random(4) {
            let mut content = String::new();
            for _ in 0..1 + random(4) {
                content.push_str(pieces[random(pieces.len())]);
            }
            if random(2) == 0 {
                spans.push(Span::new_text(content));
                continue;
            }
            // Whitespace around the content of a style is lost in too many cases.
            let content = content.replace('\n', "").trim().to_string();
            if content.is_empty() {
                continue;
            }
            let style = styles[random(styles.len())];
            let mut span = styled(style, &content);
            if style == InlineStyle::Link {
                span.link_target = Some("https://example.com/a".to_string());
            } else if style != InlineStyle::Code && random(3) == 0 {
                let inner = styles[random(styles.len() - 1)];
                // There are only two ways to write a `#`, so these don't nest
                // everywhere.
                let is_hash = |style| {
                    use InlineStyle::{Highlight, Strike, Underline};
                    matches!(style, Highlight | Strike | Underline)
                };
                if inner != style && !(is_hash(inner) && is_hash(style)) {
                    span.children.push(styled(inner, "in"));
                }
            }
            spans.push(span);
        }
        if spans.is_empty() || spans.iter().all(|span| span.text.trim().is_empty()) {
            continue;
        }
        // Nor does whitespace at the end of a line survive.
        let mut paragraph = Paragraph::new_text().with_content(spans);
        normalize(std::slice::from_mut(&mut paragraph));
        let source = write(&Document::new().with_paragraphs(vec![paragraph.clone()]));
        let mut actual = parse(&source).paragraphs;
        normalize(&mut actual);
        if actual != [paragraph.clone()] {
            failures.push(format!("{source}  got {actual:?}\n  not [{paragraph:?}]"));
        }
    }
    let count = failures.len();
    failures.truncate(5);
    assert_eq!(count, 0, "first failures:\n{}", failures.join("\n"));
}
