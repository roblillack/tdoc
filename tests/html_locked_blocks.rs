//! Blocks of HTML that must not be edited, and quotes that are cut into parts.

use std::io::Cursor;

use tdoc::{ftml, html, Document, InlineStyle, Paragraph, SourceDocument, SourceFormat, Span};

const SIGNATURE: &str = r#"<div class="signature" contenteditable="false">
  <table><tr><td><img src="cid:me" alt="Me"></td><td><b style="color:#c00">Rob</b><br>Example &middot; <a href="https://example.com">Site</a></td></tr></table>
  <div>Second line</div><ul><li>One</li><li>Two</li></ul>
</div>"#;

fn page() -> String {
    format!("<body>\n<p>Reply</p>\n{SIGNATURE}\n<p>End</p>\n</body>\n")
}

fn load(source: &str) -> SourceDocument {
    html::parse_with_locked_blocks(Cursor::new(source)).expect("parse HTML")
}

fn save(original: &SourceDocument, paragraphs: Vec<Paragraph>) -> String {
    let document = Document::new().with_paragraphs(paragraphs);
    let mut output = Vec::new();
    html::write_spliced(&mut output, original, &document).expect("write HTML");
    String::from_utf8(output).expect("UTF-8 output")
}

fn edit(source: &str, change: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let original = load(source);
    let mut paragraphs = original.document().paragraphs.clone();
    change(&mut paragraphs);
    save(&original, paragraphs)
}

fn text(text: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(text)])
}

fn quote(children: &[Paragraph]) -> Paragraph {
    Paragraph::new_quote().with_children(children.to_vec())
}

#[test]
fn locked_blocks_are_a_single_paragraph() {
    let source = page();
    let original = load(&source);
    let paragraphs = &original.document().paragraphs;
    assert_eq!(paragraphs.len(), 3);
    assert!(paragraphs[1].is_locked());
    assert!(!paragraphs[0].is_locked() && !paragraphs[2].is_locked());
    let [span] = paragraphs[1].content() else {
        panic!("{paragraphs:?}");
    };
    assert_eq!(span.raw_source(SourceFormat::Html), Some(SIGNATURE));
    assert_eq!(
        span.children[0].text,
        "Me\nRob\nExample · Site\nSecond line\n- One\n- Two"
    );
    assert_eq!(original.blocks().len(), 3);
}

#[test]
fn they_have_to_be_asked_for() {
    let source = page();
    let original = html::parse_with_source(Cursor::new(&source)).unwrap();
    let is_locked = Paragraph::is_locked;
    assert!(!original.document().paragraphs.iter().any(is_locked));
    let document = html::parse(Cursor::new(&source)).unwrap();
    assert!(!document.paragraphs.iter().any(is_locked));
}

#[test]
fn only_blocks_are_locked() {
    for source in [
        "<p>a <span contenteditable=\"false\">b</span></p>\n",
        "<p contenteditable=\"true\">a</p>\n",
        "<div contenteditable>a</div>\n",
        "<ul><li contenteditable=\"false\">a</li></ul>\n",
        // This one is never closed.
        "<p>a</p><div contenteditable=\"false\"><p>b</p>\n",
    ] {
        let original = load(source);
        let paragraphs = original.document().paragraphs.clone();
        let expected = html::parse(Cursor::new(source)).unwrap().paragraphs;
        assert_eq!(paragraphs, expected, "{source}");
        assert_eq!(save(&original, paragraphs), source);
    }
}

#[test]
fn every_kind_of_block_can_be_locked() {
    for element in [
        "<p contenteditable=\"false\">a <b>b</b></p>",
        "<H2 CONTENTEDITABLE='False'>a</H2>",
        "<blockquote contenteditable=false><p>a</p><blockquote>b</blockquote></blockquote>",
        "<table contenteditable=\"false\"><tr><th>a</th><th>b</th></tr><tr><td>c</td><td>d</td></tr></table>",
        "<div contenteditable=\"false\"><div contenteditable=\"false\">a</div><img src=\"b\"></div>",
        "<div contenteditable=\"false\"><img src=\"b\"></div>",
        "<div contenteditable=\"false\"></div>",
    ] {
        for source in [
            format!("<p>x</p>{element}<p>y</p>\n"),
            format!("<blockquote>\n<p>x</p>\n{element}\n</blockquote>\n"),
            format!("<table><tr><td><p>x</p>{element}</td></tr></table>\n"),
        ] {
            let original = load(&source);
            let mut paragraphs = original.document().paragraphs.clone();
            let inner = match &mut paragraphs[0] {
                Paragraph::Quote { children } => children,
                _ => &mut paragraphs,
            };
            assert!(
                inner.get(1).is_some_and(Paragraph::is_locked),
                "{source}: {inner:?}"
            );
            inner[0] = text("new");
            let expected = source.replace("<p>x</p>", "<p>new</p>");
            assert_eq!(save(&original, paragraphs), expected);
        }
    }
}

#[test]
fn edits_around_locked_blocks_keep_them() {
    let new = |paragraphs: &mut Vec<Paragraph>| {
        paragraphs[0] = text("Hello");
        paragraphs.insert(1, text("Above"));
        paragraphs.insert(3, text("Below"));
    };
    assert_eq!(
        edit(&page(), new),
        format!(
            "<body>\n<p>Hello</p>\n<p>Above</p>\n{SIGNATURE}\n<p>Below</p>\n<p>End</p>\n</body>\n"
        )
    );
}

#[test]
fn locked_blocks_are_moved_and_removed_as_a_whole() {
    let moved = edit(&page(), |paragraphs| paragraphs.swap(1, 2));
    assert_eq!(
        moved,
        format!("<body>\n<p>Reply</p>\n<p>End</p>\n{SIGNATURE}\n</body>\n")
    );
    let removed = edit(&page(), |paragraphs| {
        paragraphs.remove(1);
    });
    assert!(!removed.contains("signature"), "{removed}");
    let replaced = edit(&page(), |paragraphs| paragraphs[1] = text("Bye"));
    assert_eq!(
        replaced,
        "<body>\n<p>Reply</p>\n<p>Bye</p>\n<p>End</p>\n</body>\n"
    );
    // Into a place where everything is written anew.
    let quoted = edit(&page(), |paragraphs| {
        let block = paragraphs.remove(1);
        paragraphs.push(quote(&[text("x"), block]));
    });
    assert!(quoted.contains(SIGNATURE), "{quoted}");
    assert!(!quoted.contains("<p><div"), "{quoted}");
}

#[test]
fn locked_blocks_are_written_without_a_source() {
    let original = load(&page());
    let mut output = Vec::new();
    html::write(&mut output, original.document()).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(
        output,
        format!("<p>Reply</p>\n\n{SIGNATURE}\n\n<p>End</p>\n")
    );
    // Other formats get the text.
    let output = ftml::Writer::new()
        .write_to_string(original.document())
        .unwrap();
    assert!(
        output.contains("Second line") && !output.contains("contenteditable"),
        "{output}"
    );
}

const MAIL: &str = r#"<p>Hi</p>
<blockquote type="cite" style="color:gray">
<style>p > b { margin: 0 }</style>
<div class="outer" lang="en">
<p class="a"><span style="color:red">One</span></p>
<p class="b">Two words</p>
<div class="inner"><p class="c">Three</p>
<table style="background:#eee"><tr><td width="9"><p class="d">Four</p></td></tr></table></div>
<p class="e">Five</p>
</div>
</blockquote>
<p>Bye</p>
"#;

fn mail_parts() -> (SourceDocument, Vec<Paragraph>) {
    let original = load(MAIL);
    let children = original.document().paragraphs[1].children().to_vec();
    assert_eq!(children.len(), 5);
    (original, children)
}

#[test]
fn both_parts_of_a_quote_keep_their_source() {
    let (original, children) = mail_parts();
    let output = save(
        &original,
        vec![
            text("Hi"),
            quote(&children[..3]),
            text("Answer"),
            quote(&children[3..]),
            text("Bye"),
        ],
    );
    let expected = r#"<p>Hi</p>
<blockquote type="cite" style="color:gray">
<style>p > b { margin: 0 }</style>
<div class="outer" lang="en">
<p class="a"><span style="color:red">One</span></p>
<p class="b">Two words</p>
<div class="inner"><p class="c">Three</p></div></div>
</blockquote>
<p>Answer</p>
<blockquote type="cite" style="color:gray">
<style>p > b { margin: 0 }</style>
<div class="outer" lang="en">
<div class="inner">
<table style="background:#eee">
<tr>
<td width="9">
<p class="d">Four</p></td></tr></table></div>
<p class="e">Five</p></div>
</blockquote>
<p>Bye</p>
"#;
    assert_eq!(output, expected);
}

#[test]
fn a_quote_can_be_cut_at_any_place() {
    let (original, children) = mail_parts();
    for cut in 1..children.len() {
        let output = save(
            &original,
            vec![
                text("Hi"),
                quote(&children[..cut]),
                text("Answer"),
                quote(&children[cut..]),
                text("Bye"),
            ],
        );
        for class in ["a", "b", "c", "d", "e"] {
            let count = output.matches(&format!("<p class=\"{class}\">")).count();
            assert_eq!(count, 1, "{cut}: {output}");
        }
        for name in ["blockquote", "div", "table", "tr", "td", "p"] {
            let starts = output.matches(&format!("<{name}>")).count()
                + output.matches(&format!("<{name} ")).count();
            let ends = output.matches(&format!("</{name}>")).count();
            assert_eq!(starts, ends, "{name}, {cut}: {output}");
        }
        // Reading it again gives the same document.
        let read = load(&output).document().paragraphs.clone();
        assert_eq!(read[1], quote(&children[..cut]));
        assert_eq!(read[3], quote(&children[cut..]));
    }
}

#[test]
fn a_quote_can_be_cut_within_a_paragraph() {
    let (original, children) = mail_parts();
    let output = save(
        &original,
        vec![
            text("Hi"),
            quote(&[children[0].clone(), text("Two")]),
            text("Answer"),
            quote(&[text("words"), children[2].clone()]),
            text("Another"),
            quote(&children[4..]),
            text("Bye"),
        ],
    );
    assert!(output.contains("<p class=\"b\">Two</p>"), "{output}");
    assert!(output.contains("<p class=\"b\">words</p>"), "{output}");
    assert!(
        !output.contains("Four") && !output.contains("<table"),
        "{output}"
    );
    assert_eq!(output.matches("type=\"cite\"").count(), 3);
}

#[test]
fn a_quote_that_was_only_trimmed_is_not_a_part() {
    let source = "<blockquote class=\"q\"><!-- a --><p>One</p>\n<p>Two</p></blockquote>\n";
    let output = edit(source, |paragraphs| {
        paragraphs[0].children_mut().pop();
    });
    assert!(
        output.starts_with("<blockquote class=\"q\"><!-- a --><p>One</p>"),
        "{output}"
    );
}

#[test]
fn the_structure_of_spans_does_not_matter() {
    let source = "<p>The <b><span class=\"r\">Q3 <i>num</i>bers</span></b> are</p>\n<p>End</p>\n";
    let style = |style, children: &[Span]| Span::new_styled(style).with_children(children.to_vec());
    let bold = |spans: &[Span]| style(InlineStyle::Bold, spans);
    let number = Span::new_text("num");
    let same = vec![
        Span::new_text("The "),
        bold(&[Span::new_text("Q3 ")]),
        style(InlineStyle::Italic, &[bold(std::slice::from_ref(&number))]),
        bold(&[Span::new_text("be"), Span::new_text("rs")]),
        Span::new_text(" are"),
    ];
    let original = load(source);
    assert_ne!(original.document().paragraphs[0].content(), same);
    let with = |content: &[Span]| {
        edit(source, |paragraphs| {
            *paragraphs[0].content_mut() = content.to_vec()
        })
    };
    assert_eq!(with(&same), source);
    // Without the italic text, it is an edit.
    let mut other = same.clone();
    other[2] = bold(&[number]);
    assert_ne!(with(&other), source);
    let mut other = same;
    other[4] = Span::new_text(" were");
    assert!(with(&other).contains(" were</p>"));
}

#[test]
fn blocks_in_alerts_can_be_locked() {
    let locked = "<div contenteditable=\"false\"><div>Rob</div></div>";
    let html = format!(
        "<div class=\"markdown-alert markdown-alert-note\">\n\
         <p class=\"markdown-alert-title\">Note</p>\n<p>One</p>\n{locked}\n<p>Two</p>\n</div>\n\
         <p>Below</p>\n"
    );
    let saved = edit(&html, |paragraphs| {
        let [alert, below] = paragraphs.as_mut_slice() else {
            panic!("{paragraphs:?}");
        };
        assert!(alert.alert().is_some());
        let locks: Vec<_> = alert.children().iter().map(|p| p.is_locked()).collect();
        assert_eq!(locks, [false, true, false]);
        *below = text("Changed");
    });
    assert_eq!(saved, html.replace("Below", "Changed"));
}
