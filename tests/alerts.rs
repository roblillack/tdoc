//! Alerts, which are called admonitions in AsciiDoc.
#![cfg(all(feature = "markdown", feature = "asciidoc"))]

use std::io::Cursor;
use tdoc::formatter::{Formatter, FormattingStyle};
use tdoc::{asciidoc, ftml, gemini, html, markdown};
use tdoc::{AlertKind, Document, Paragraph, ParagraphType, Span};

fn parse(source: &str) -> Document {
    markdown::parse(Cursor::new(source)).expect("parse Markdown")
}

fn write(document: &Document) -> String {
    let mut output = Vec::new();
    markdown::write(&mut output, document).expect("write Markdown");
    String::from_utf8(output).expect("UTF-8 output")
}

/// Edits `source` and writes only what has changed.
fn edit(source: &str, edit: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let parsed = markdown::parse_with_source(Cursor::new(source)).expect("parse Markdown");
    let mut document = parsed.document().clone();
    edit(&mut document.paragraphs);
    let mut output = Vec::new();
    markdown::write_spliced(&mut output, &parsed, &document).expect("write Markdown");
    let output = String::from_utf8(output).expect("UTF-8 output");
    assert_eq!(parse(&output), document, "{source:?} -> {output:?}");
    output
}

fn text(text: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(text)])
}

fn alert(kind: AlertKind, children: Vec<Paragraph>) -> Paragraph {
    Paragraph::new_alert(kind).with_children(children)
}

fn set_alert(paragraph: &mut Paragraph, kind: Option<AlertKind>) {
    let children = paragraph.children().to_vec();
    *paragraph = match kind {
        Some(kind) => alert(kind, children),
        None => Paragraph::new_quote().with_children(children),
    };
}

#[test]
fn names() {
    for kind in AlertKind::ALL {
        assert_eq!(AlertKind::from_name(kind.name()), Some(kind.clone()));
        assert_eq!(AlertKind::from_name(&kind.title()), Some(kind));
    }
    let bug = AlertKind::from_name("bug").unwrap();
    assert_eq!((bug.name(), bug.title().as_str()), ("BUG", "Bug"));
    for name in ["", "a b", "a]", "ä"] {
        assert_eq!(AlertKind::from_name(name), None);
    }
}

#[test]
fn markdown_alerts_are_parsed() {
    let note = |children| vec![alert(AlertKind::Note, children)];
    let list = Paragraph::new_unordered_list().with_entries(vec![vec![text("a")]]);
    for (source, expected) in [
        ("> [!NOTE]\n> a\n> b\n", note(vec![text("a b")])),
        ("> [!note]  \n> a\n", note(vec![text("a")])),
        ("> [!NOTE]\r\n> a\r\n", note(vec![text("a")])),
        ("> [!NOTE]\na\n", note(vec![text("a")])),
        (">[!NOTE]\n>\n>a\n", note(vec![text("a")])),
        ("> [!NOTE]\n", note(vec![])),
        ("> [!NOTE]\n> - a\n", note(vec![list])),
        (
            "> [!NOTE]\n> > [!Bug]\n> > a\n>\n> b\n",
            note(vec![
                alert(AlertKind::Other("BUG".into()), vec![text("a")]),
                text("b"),
            ]),
        ),
        (
            "> a\n>\n> \\[!NOTE\\]\n",
            vec![Paragraph::new_quote().with_children(vec![text("a"), text("[!NOTE]")])],
        ),
        (
            "> \\[!NOTE\\]\n> a\n",
            vec![Paragraph::new_quote().with_children(vec![text("[!NOTE] a")])],
        ),
        ("\\[!NOTE\\] a\n", vec![text("[!NOTE] a")]),
    ] {
        let document = parse(source);
        assert_eq!(document.paragraphs, expected, "{source:?}");
        assert_eq!(edit(source, |_| ()), source);
        assert_eq!(parse(&write(&document)), document, "{source:?}");
    }
}

/// Whatever the first block is, it must not become a part of the first line.
#[test]
fn markdown_alerts_can_start_with_anything() {
    let sources = [
        "a",
        "\\===",
        "\\- a",
        "# a",
        "a\n===",
        "```\na\n```",
        "    a",
        "- a",
        "- [ ] a",
        "1. a",
        "3. a",
        "> a",
        "> [!TIP]\n> a",
        "---",
        "| a | b |\n| --- | --- |\n| c | d |",
        "a\n: b",
        "<div>a</div>",
        "<!-- a -->",
        "[^1]: a",
        "![a](b)",
        "[^1] a",
        "**a**",
    ];
    for source in sources {
        let children = parse(&format!("{source}\n")).paragraphs;
        if children.is_empty() {
            continue;
        }
        let expected = Document::new().with_paragraphs(vec![alert(AlertKind::Tip, children)]);
        let written = write(&expected);
        assert_eq!(parse(&written), expected, "{source:?} -> {written:?}");

        // The same if it replaces something, and if a quote is turned into an alert.
        let children = expected.paragraphs[0].children().to_vec();
        for before in ["> [!TIP]\n> x\n", "> [!TIP]\n>\n> x\n>\n> y\n"] {
            edit(before, |paragraphs| {
                *paragraphs[0].children_mut() = children.clone();
            });
        }
        let quote: String = source.lines().map(|line| format!("> {line}\n")).collect();
        let is_same = parse(&quote).paragraphs.first().map(Paragraph::children) == Some(&children);
        if is_same && children[0].alert().is_none() {
            edit(&quote, |paragraphs| {
                set_alert(&mut paragraphs[0], Some(AlertKind::Tip));
            });
        }
    }
}

#[test]
fn only_edited_parts_of_markdown_alerts_are_written() {
    let source = "* > [!note]\n  > *a*  b\n  >\n  > * c\n\n> [!Tip]\n>\n> __d__\n\n> e\n> *f*\n";
    let change_first = |kind: Option<AlertKind>| {
        edit(source, |paragraphs| {
            let mut entries = paragraphs[0].entries().to_vec();
            set_alert(&mut entries[0][0], kind);
            paragraphs[0] = Paragraph::new_unordered_list().with_entries(entries);
        })
    };
    assert_eq!(
        change_first(Some(AlertKind::Caution)),
        source.replace("[!note]", "[!CAUTION]")
    );
    assert_eq!(change_first(None), source.replace("[!note]\n  > ", ""));
    assert_eq!(
        edit(source, |paragraphs| {
            set_alert(&mut paragraphs[1], None);
        }),
        source.replace("[!Tip]\n>\n> ", "")
    );
    assert_eq!(
        edit(source, |paragraphs| {
            set_alert(&mut paragraphs[2], Some(AlertKind::Important));
        }),
        source.replace("> e", "> [!IMPORTANT]\n> e")
    );
    // The first line stays as it is.
    assert_eq!(
        edit(source, |paragraphs| {
            paragraphs[1].children_mut().insert(0, text("new"));
        }),
        source.replace("> __d__", "> new\n>\n> __d__")
    );
    assert_eq!(
        edit(source, |paragraphs| {
            paragraphs[1].children_mut()[0] = text("new");
        }),
        source.replace("__d__", "new")
    );
    // A line without a marker continues the paragraph, but not the quote.
    assert_eq!(
        edit("> [!NOTE]\na\n", |paragraphs| {
            paragraphs[0].children_mut().push(text("b"));
        }),
        "> [!NOTE]\na\n>\n> b\n"
    );
    // Without any text, there's only the first line.
    assert_eq!(
        edit("> [!note]\n> a\n\nb\n", |paragraphs| {
            paragraphs[0].children_mut().clear();
        }),
        "> [!NOTE]\n\nb\n"
    );
    assert_eq!(
        edit("> [!note]\n\nb\n", |paragraphs| {
            set_alert(&mut paragraphs[0], Some(AlertKind::Tip));
        }),
        "> [!TIP]\n\nb\n"
    );
    let source = "> [!note]\n\nb\n";
    let parsed = markdown::parse_with_source(Cursor::new(source)).unwrap();
    let mut document = parsed.document().clone();
    document.paragraphs[0].children_mut().push(text(""));
    let mut output = Vec::new();
    markdown::write_spliced(&mut output, &parsed, &document).unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), source);
    assert_eq!(
        edit("> [!note]\n\nb\n", |paragraphs| {
            paragraphs[0].children_mut().push(text("a"));
        }),
        "> [!NOTE]\n> a\n\nb\n"
    );
}

#[test]
fn asciidoc_admonitions_are_alerts() {
    let parse = |source: &str| asciidoc::parse(Cursor::new(source)).expect("parse AsciiDoc");
    for (source, expected) in [
        ("NOTE: a\n", alert(AlertKind::Note, vec![text("a")])),
        ("[TIP]\na\n", alert(AlertKind::Tip, vec![text("a")])),
        (
            "[WARNING]\n====\na\n\nb\n====\n",
            alert(AlertKind::Warning, vec![text("a"), text("b")]),
        ),
    ] {
        let document = parse(source);
        assert_eq!(document.paragraphs, vec![expected], "{source}");
        let mut output = Vec::new();
        asciidoc::write(&mut output, &document).expect("write AsciiDoc");
        let written = String::from_utf8(output).unwrap();
        assert_eq!(parse(&written), document, "{written}");

        let parsed = asciidoc::parse_with_source(Cursor::new(source)).expect("parse AsciiDoc");
        let splice = |document: &Document| {
            let mut output = Vec::new();
            asciidoc::write_spliced(&mut output, &parsed, document).expect("write AsciiDoc");
            let output = String::from_utf8(output).unwrap();
            assert_eq!(&parse(&output), document, "{output}");
            output
        };
        assert_eq!(splice(&document), source);
        let mut edited = document.clone();
        edited.paragraphs[0].children_mut()[0] = text("new");
        assert_eq!(splice(&edited), source.replace("a\n", "new\n"));
        for kind in [Some(AlertKind::Caution), None] {
            let mut edited = document.clone();
            set_alert(&mut edited.paragraphs[0], kind);
            splice(&edited);
        }
    }

    let nested = alert(
        AlertKind::Note,
        vec![
            Paragraph::new_quote().with_children(vec![alert(AlertKind::Tip, vec![text("a")])]),
            text("b"),
        ],
    );
    let document = Document::new().with_paragraphs(vec![nested]);
    let mut output = Vec::new();
    asciidoc::write(&mut output, &document).expect("write AsciiDoc");
    let written = String::from_utf8(output).unwrap();
    assert_eq!(parse(&written), document, "{written}");
}

#[test]
fn html_alerts() {
    let parse = |source: &str| html::parse(Cursor::new(source)).expect("parse HTML");
    let document = Document::new().with_paragraphs(vec![
        alert(AlertKind::Note, vec![text("a"), text("b")]),
        alert(AlertKind::Other("BUG".into()), vec![text("c")]),
        Paragraph::new_quote().with_children(vec![text("Note"), text("d")]),
    ]);
    let mut output = Vec::new();
    html::write(&mut output, &document).expect("write HTML");
    let source = String::from_utf8(output).unwrap();
    assert!(source.contains("<blockquote class=\"markdown-alert markdown-alert-note\">"));
    assert!(source.contains("<p class=\"markdown-alert-title\">Note</p>"));
    assert_eq!(parse(&source), document);

    let parsed = html::parse_with_source(Cursor::new(source.as_str())).expect("parse HTML");
    let splice = |document: &Document| {
        let mut output = Vec::new();
        html::write_spliced(&mut output, &parsed, document).expect("write HTML");
        let output = String::from_utf8(output).unwrap();
        assert_eq!(&parse(&output), document, "{output}");
        output
    };
    assert_eq!(splice(&document), source);
    let mut edited = document.clone();
    edited.paragraphs[0].children_mut()[0] = text("new");
    assert_eq!(splice(&edited), source.replace("<p>a</p>", "<p>new</p>"));
    edited.paragraphs[0].children_mut().insert(0, text("first"));
    splice(&edited);
    edited.paragraphs[0].children_mut().drain(..2);
    splice(&edited);
    let mut edited = document.clone();
    set_alert(&mut edited.paragraphs[0], Some(AlertKind::Tip));
    set_alert(&mut edited.paragraphs[1], None);
    set_alert(&mut edited.paragraphs[2], Some(AlertKind::Warning));
    splice(&edited);
}

/// These have no alerts, but people have to know what they are looking at.
#[test]
fn other_formats_show_the_title() {
    let document = Document::new().with_paragraphs(vec![alert(AlertKind::Tip, vec![text("a")])]);
    let mut output = Vec::new();
    ftml::write(&mut output, &document).expect("write FTML");
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("<p><b>Tip</b></p>"), "{output}");
    let quote = &ftml::parse(Cursor::new(output)).unwrap().paragraphs[0];
    assert_eq!(quote.paragraph_type(), ParagraphType::Quote);
    assert_eq!(quote.children().len(), 2);

    let mut output = Vec::new();
    gemini::write(&mut output, &document).expect("write Gemini");
    assert_eq!(String::from_utf8(output).unwrap(), "> Tip\n> a\n");
}

#[test]
fn quotes_in_list_items_can_have_several_paragraphs() {
    for source in [
        "- > a\n  >\n  > b\n",
        "1. > [!NOTE]\n   > a\n   >\n   > b\n",
    ] {
        let document = parse(source);
        assert_eq!(write(&document).replace("> \n", ">\n"), source);
    }
}

#[test]
fn captions_replace_the_titles_of_alerts() {
    let source = "= T\n:note-caption: Remarque\n:tip-caption!:\n\nNOTE: a\n\nTIP: b\n\n\
        [cols=\"a\"]\n|===\n|NOTE: c\n|===\n";
    let document = asciidoc::parse(Cursor::new(source)).unwrap();
    assert_eq!(document.paragraphs[1].alert(), Some(&AlertKind::Note));
    let cell = &document.paragraphs[3].rows()[0].cells[0];
    assert!(format!("{cell:?}").contains("Remarque"), "{cell:?}");

    let mut outputs = vec![Vec::new(); 4];
    html::write(&mut outputs[0], &document).unwrap();
    ftml::write(&mut outputs[1], &document).unwrap();
    gemini::write(&mut outputs[2], &document).unwrap();
    tdoc::formatter::Formatter::new_ascii(&mut outputs[3])
        .write_document(&document)
        .unwrap();
    for output in &outputs {
        let output = String::from_utf8_lossy(output);
        assert_eq!(output.matches("Remarque").count(), 2, "{output}");
        assert!(
            output.contains("Tip") && !output.contains("Note"),
            "{output}"
        );
    }
    let html = String::from_utf8(outputs.swap_remove(0)).unwrap();
    let read = html::parse(Cursor::new(html)).unwrap();
    assert_eq!(read.paragraphs[1], document.paragraphs[1]);

    // The caption itself is kept.
    let mut output = Vec::new();
    asciidoc::write(&mut output, &document).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains(":note-caption: Remarque\n"), "{output}");
    assert!(output.contains("[NOTE]\n"), "{output}");
}

fn format(source: &str, mut style: FormattingStyle, width: usize) -> String {
    style.wrap_width = width;
    let mut output = Vec::new();
    Formatter::new(&mut output, style)
        .write_document(&parse(source))
        .unwrap();
    String::from_utf8(output).unwrap()
}

const NESTED: &str =
    "a\n\n> [!TIP]\n> Some *text* to be wrapped\n>\n> > [!CAUTION]\n> > [b](c)\n>\n> d\n
1. e\n\n   > [!NOTE]\n   > f\n";

#[test]
fn plain_text_alerts_have_a_line_on_each_side() {
    let output = format(NESTED, FormattingStyle::ascii(), 24);
    let expected = "\
a

| Tip                  |
|                      |
| Some text to be      |
| wrapped              |
|                      |
| | Caution          | |
| |                  | |
| | b\u{b9}               | |
|                      |
| d                    |

 1. e

    | Note             |
    |                  |
    | f                |
";
    // Blank lines in lists are indented.
    let lines: Vec<_> = output.lines().map(str::trim_end).collect();
    assert!(lines.join("\n").starts_with(expected), "{output}");
    assert!(output.trim_end().ends_with("c"), "{output}");
}

#[test]
fn terminal_alerts_have_a_colored_bar() {
    let output = format(NESTED, FormattingStyle::ansi(), 24);
    let bar = |color: i32| format!("\x1b[{color}m▌\x1b[39m ");
    let (note, tip, caution) = (bar(34), bar(32), bar(31));
    for line in [
        format!("{tip}\x1b[1mTip\x1b[22m"),
        tip.clone(),
        format!("{tip}Some \x1b[3mtext\x1b[23m to be"),
        format!("{tip}wrapped"),
        format!("{tip}{caution}\x1b[1mCaution\x1b[22m"),
        format!("{tip}d"),
        format!("    {note}f"),
    ] {
        assert!(output.lines().any(|l| l == line), "{line:?} in {output:?}");
    }
    assert!(!output.contains('|'), "{output}");
}
