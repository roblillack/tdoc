//! Saving an edited HTML file without touching the rest of it.

use std::io::Cursor;

use tdoc::{html, Paragraph, SourceFormat, Span};

/// Edits the document read from `source`, and returns the new source.
fn edit(source: &str, change: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let original = html::parse_with_source(Cursor::new(source)).expect("parse HTML");
    let mut document = original.document().clone();
    change(&mut document.paragraphs);
    let mut output = Vec::new();
    html::write_spliced(&mut output, &original, &document).expect("write HTML");
    String::from_utf8(output).expect("UTF-8 output")
}

fn text(text: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(text)])
}

/// Replaces `old` with `new` in the first text that contains it.
fn replace(paragraphs: &mut [Paragraph], old: &str, new: &str) {
    fn in_spans(spans: &mut [Span], old: &str, new: &str) -> bool {
        spans.iter_mut().any(|span| {
            let found = span.text.contains(old);
            if found {
                span.text = span.text.replacen(old, new, 1);
            }
            found || in_spans(&mut span.children, old, new)
        })
    }
    fn in_paragraphs(paragraphs: &mut [Paragraph], old: &str, new: &str) -> bool {
        paragraphs.iter_mut().any(|paragraph| match paragraph {
            Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
                in_paragraphs(children, old, new)
            }
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries
                .iter_mut()
                .any(|entry| in_paragraphs(entry, old, new)),
            Paragraph::Checklist { items } => items
                .iter_mut()
                .any(|item| in_spans(&mut item.content, old, new)),
            Paragraph::Table { rows } => rows
                .iter_mut()
                .flat_map(|row| &mut row.cells)
                .any(|cell| in_spans(&mut cell.content, old, new)),
            Paragraph::DefinitionList { items } => items
                .iter_mut()
                .any(|item| item.terms.iter_mut().any(|term| in_spans(term, old, new))),
            Paragraph::HorizontalRule => false,
            leaf => in_spans(leaf.content_mut(), old, new),
        })
    }
    assert!(in_paragraphs(paragraphs, old, new), "{old:?} not found");
}

const PAGE: &str = r#"<!DOCTYPE html>
<html lang="de">
<head>
  <meta charset="utf-8">
  <title>Title</title>
  <style>p { color: red }</style>
</head>
<body class="page">
  <!-- Navigation -->
  <nav><a href="/">Home</a></nav>
  <div id="main">
    <h1 id="top">Heading</h1>
    <p class="lead">First <b>bold</b> paragraph.</p>
    <p>
      Second
      paragraph.
    </p>

    <blockquote cite="x">
      Bare quote
      <p style="a">In a quote</p>
    </blockquote>
    <ul class="list">
      <li id="one">One</li>
      <li>Two
        <ol start="3"><li>Nested</li></ol>
      </li>
    </ul>
    <h4>Deep heading</h4>
    <section><span class="s">Just a span</span></section>
    <pre class="code"><code class="language-rust">fn main() {
    a &lt; b
}
</code></pre>
    <table class="t"><tr><th>H</th><td>Cell</td></tr></table>
    <dl class="d"><dt>Term</dt><dd>Definition</dd></dl>
    <p>Unclosed
    <hr class="line">
    Bare &amp;amp; text &copy;
  </div>
  <script>if (a < b) { "<p>" }</script>
</body>
</html>
"#;

#[test]
fn unchanged_pages_are_byte_identical() {
    assert_eq!(edit(PAGE, |_| {}), PAGE);
    let page = PAGE.replace('\n', "\r\n");
    assert_eq!(edit(&page, |_| {}), page);
}

#[test]
fn editing_text_changes_nothing_else() {
    for (old, new) in [
        ("Heading", "New heading"),
        ("First ", "The first "),
        ("Bare quote", "New quote"),
        ("In a quote", "In a new quote"),
        ("One", "New one"),
        ("Nested", "New nested"),
        ("Deep heading", "New deep heading"),
        ("Just a span", "Still a span"),
        ("fn main", "fn new"),
        ("Unclosed", "Still unclosed"),
    ] {
        let output = edit(PAGE, |paragraphs| replace(paragraphs, old, new));
        assert_eq!(output, PAGE.replacen(old, new, 1), "{old}");
    }
}

#[test]
fn entities_survive_an_edit() {
    let output = edit(PAGE, |paragraphs| replace(paragraphs, "Bare &", "New &"));
    assert_eq!(
        output,
        PAGE.replace("Bare &amp;amp; text &copy;", "New &amp;amp; text ©")
    );
}

#[test]
fn tables_and_definition_lists_keep_their_tag() {
    let output = edit(PAGE, |paragraphs| {
        replace(paragraphs, "Cell", "New cell");
        replace(paragraphs, "Term", "New term");
    });
    for part in [
        "<table class=\"t\">",
        "New cell",
        "<dl class=\"d\">",
        "New term",
    ] {
        assert!(output.contains(part), "{part}: {output}");
    }
    let (start, end) = (PAGE.find("<table").unwrap(), PAGE.find("</dl>").unwrap());
    assert!(output.starts_with(&PAGE[..start]) && output.ends_with(&PAGE[end..]));
}

#[test]
fn paragraphs_are_added_next_to_the_previous_one() {
    let source = "<body>\n  <div>\n    <p>a</p>\n\n    <p>b</p>\n  </div>\n</body>\n";
    assert_eq!(
        edit(source, |paragraphs| paragraphs.push(text("c"))),
        source.replace("<p>b</p>", "<p>b</p>\n\n    <p>c</p>")
    );
    assert_eq!(
        edit(source, |paragraphs| paragraphs.insert(0, text("c"))),
        source.replace("<p>a</p>", "<p>c</p>\n\n    <p>a</p>")
    );
    assert_eq!(
        edit(source, |paragraphs| paragraphs.swap(0, 1)),
        source
            .replace('a', "x")
            .replace("<p>b", "<p>a")
            .replace("<p>x", "<p>b")
    );
    assert_eq!(
        edit(source, |paragraphs| drop(paragraphs.remove(0))),
        source.replace("<p>a</p>\n\n    ", "")
    );
    // Those without content would not be read again, and pile up.
    assert_eq!(
        edit(source, |paragraphs| paragraphs.insert(1, text(""))),
        source
    );
}

#[test]
fn pages_without_content_can_be_filled() {
    let page = "<html><head><title>T</title></head><body class=\"a\">\n</body></html>\n";
    assert_eq!(
        edit(page, |paragraphs| paragraphs.push(text("a"))),
        page.replace("\n</body>", "\n<p>a</p>\n</body>")
    );
    let output = edit("", |paragraphs| paragraphs.push(text("a")));
    assert!(output.starts_with("<!DOCTYPE html>"), "{output}");
}

#[test]
fn new_items_look_like_their_siblings() {
    let source = "<ul>\n  <li class=\"a\">a</li>\n  <li>b</li>\n</ul>\n";
    let push = |source: &str| {
        edit(source, |paragraphs| {
            let Paragraph::UnorderedList { entries } = &mut paragraphs[0] else {
                panic!("not a list");
            };
            entries.push(vec![text("c")]);
        })
    };
    assert_eq!(
        push(source),
        source.replace("b</li>", "b</li>\n  <li>c</li>")
    );
    assert_eq!(push("<ul><li>a<li>b</ul>"), "<ul><li>a<li>b<li>c</li></ul>");
    let source = "<ul>\n  <li>\n    <p>a</p>\n  </li>\n</ul>\n";
    assert_eq!(
        push(source),
        source.replace("  </li>\n", "  </li>\n  <li>\n    <p>c</p>\n  </li>\n")
    );
}

#[test]
fn toggling_a_task_only_changes_its_box() {
    let source = "<ul>\n<li><input class=\"x\" type=\"checkbox\" checked=\"\" disabled> a</li>\n\
                  <li><input type=\"checkbox\" />b\n<ul><li><input type=checkbox> c</li></ul></li>\n</ul>\n";
    let toggle = |idx: usize, checked| {
        edit(source, |paragraphs| {
            let Paragraph::Checklist { items } = &mut paragraphs[0] else {
                panic!("not a checklist");
            };
            match idx {
                2 => items[1].children[0].checked = checked,
                idx => items[idx].checked = checked,
            }
        })
    };
    assert_eq!(toggle(0, false), source.replace(" checked=\"\"", ""));
    assert_eq!(
        toggle(1, true),
        source.replace("\"checkbox\" />", "\"checkbox\" checked />")
    );
    assert_eq!(
        toggle(2, true),
        source.replace("=checkbox>", "=checkbox checked>")
    );
    assert_eq!(
        edit(source, |paragraphs| replace(paragraphs, "b", "new")),
        source.replace(" />b", " /> new")
    );
}

#[test]
fn neighboring_text_stays_apart() {
    let output = edit("a<hr>b<hr>c", |paragraphs| drop(paragraphs.remove(1)));
    assert_eq!(output, "a<p>b</p><hr>c");
}

#[test]
fn images_are_kept() {
    let source =
        "<p>An <img alt=\"Alt\"\n     class=\"c\" src=\"a.png\"> image</p>\n<img src=\"b.png\">\n";
    let original = html::parse_with_source(Cursor::new(source)).expect("parse HTML");
    let paragraphs = &original.document().paragraphs;
    let image = &paragraphs[0].content()[1];
    assert_eq!(image.children[0].text, "Alt");
    assert_eq!(image.link_target.as_deref(), Some("a.png"));
    assert!(image.raw_source(SourceFormat::Html).is_some());
    assert_eq!(paragraphs.len(), 2);

    let output = edit(source, |paragraphs| replace(paragraphs, "An", "The"));
    assert!(
        output.contains("class=\"c\" src=\"a.png\"/> image"),
        "{output}"
    );
    // Other readers of HTML don't get to see any images.
    assert_eq!(
        html::parse(Cursor::new(source)).unwrap().paragraphs.len(),
        1
    );
}

/// Edits every paragraph of all HTML files in the tests. The others must stay as they
/// are, and saving without changes must not change anything.
#[test]
fn edits_of_real_files_stay_local() {
    let mut files: Vec<_> = std::fs::read_dir("tests/data/html")
        .expect("test files")
        .map(|entry| entry.expect("test file").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "html"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let source = std::fs::read_to_string(&path).expect("read test file");
        assert_eq!(edit(&source, |_| {}), source, "{path:?}");

        let original = html::parse_with_source(Cursor::new(&source)).expect("parse HTML");
        let paragraphs = &original.document().paragraphs;
        for idx in (0..paragraphs.len()).step_by(1 + paragraphs.len() / 10) {
            if !paragraphs[idx].is_leaf() || paragraphs[idx].content().is_empty() {
                continue;
            }
            let output = edit(&source, |paragraphs| {
                paragraphs[idx]
                    .content_mut()
                    .insert(0, Span::new_text("New "));
            });
            let reread = html::parse_with_source(Cursor::new(output)).expect("parse output");
            let reread = &reread.document().paragraphs;
            assert_eq!(reread.len(), paragraphs.len(), "{path:?}: {idx}");
            assert_eq!(reread[..idx], paragraphs[..idx], "{path:?}: {idx}");
            assert_eq!(reread[idx + 1..], paragraphs[idx + 1..], "{path:?}: {idx}");
        }
    }
}
