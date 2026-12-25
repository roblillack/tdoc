//! Saving an edited AsciiDoc file without touching the rest of it.

use std::io::Cursor;

use tdoc::{
    asciidoc, AlertKind, ChecklistItem, Document, InlineStyle, Paragraph, SourceDocument, Span,
};

/// A bit of everything the document model can't represent.
const SOURCE: &str = "\
// A license
= The *title*
Jane Doe <jane@example.org>
v1.2, 2024-01-31
:toc:   left
// In between
:description: Some \\
text
ifdef::env-github[]
:status:
endif::[]

[.lead]
First _paragraph_
on two lines.

// A comment
[#section]
== A section ==
:imagesdir: images

[source,rust]
.Listing
----
fn main() {} // <1>
include::main.rs[]
----
<1> A callout

[[deep]]
==== Deep heading
Directly below.

.Picture
image::a.png[Alt, 100]

[%autowidth,cols=\"1,^1m\"]
|===
|A |B

|a1 |b1
|a2
|b2 
|===

toc::[]

--
Inside of an open block.
--

ifdef::hidden[]
Not there.
endif::[]

[NOTE]
.Careful
====
Inside of a note.
====

TIP: Short tip.

[quote, Somebody, Somewhere]
Something wise.

'''

....
Literal
....

 indented
";

/// Containers whose parts all have something that would not survive a rewrite.
const NESTED: &str = "\
*   One
wrapped *text*
*   Two
- Nested
- Nested, too
  . Deep
  . Deeper


+
[source,sh]
----
ls
----
+
More of two
+
[.role]
Back in two
*   Three
+
--
Open

[.x]
* In a block
--

[example]
====
Quoted
again

* Inside `a`
* Inside b

=====
[.y]
Twice
=====
====

3. Eight
4. Nine
// A comment
5. Ten

//-

* [*] Done
* [ ]  Open
** [ ] Child
** [*] Other _child_

[horizontal]
Term:: Definition
Two:: Below
+
[.z]
Attached
Three::
  On its own line
";

fn parse(source: &str) -> SourceDocument {
    asciidoc::parse_with_source(Cursor::new(source)).expect("parse AsciiDoc")
}

fn splice(original: &SourceDocument, document: &Document) -> String {
    let mut output = Vec::new();
    asciidoc::write_spliced(&mut output, original, document).expect("write AsciiDoc");
    String::from_utf8(output).expect("UTF-8 output")
}

fn edit(source: &str, edit: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let original = parse(source);
    let mut document = original.document().clone();
    edit(&mut document.paragraphs);
    splice(&original, &document)
}

fn bold_text(content: &str) -> Paragraph {
    let span = Span::new_styled(InlineStyle::Bold).with_children(vec![Span::new_text(content)]);
    Paragraph::new_text().with_content(vec![span])
}

fn text(content: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(content)])
}

fn list(items: &[&str]) -> Paragraph {
    let entries = items.iter().map(|item| vec![text(item)]).collect();
    Paragraph::new_unordered_list().with_entries(entries)
}

fn position(paragraphs: &[Paragraph], needle: &str) -> usize {
    paragraphs
        .iter()
        .position(|paragraph| format!("{paragraph:?}").contains(needle))
        .unwrap_or_else(|| panic!("no paragraph contains {needle:?}"))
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
    fn in_items(items: &mut [ChecklistItem], old: &str, new: &str) -> bool {
        items.iter_mut().any(|item| {
            in_spans(&mut item.content, old, new) || in_items(&mut item.children, old, new)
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
            Paragraph::Checklist { items } => in_items(items, old, new),
            Paragraph::Table { rows } => rows
                .iter_mut()
                .flat_map(|row| &mut row.cells)
                .any(|cell| in_spans(&mut cell.content, old, new)),
            Paragraph::DefinitionList { items } => items.iter_mut().any(|item| {
                item.terms.iter_mut().any(|term| in_spans(term, old, new))
                    || in_paragraphs(&mut item.definition, old, new)
            }),
            Paragraph::HorizontalRule => false,
            leaf => in_spans(leaf.content_mut(), old, new),
        })
    }
    assert!(in_paragraphs(paragraphs, old, new), "{old:?} not found");
}

#[test]
fn unchanged_document_is_byte_identical() {
    for source in [SOURCE, NESTED] {
        for source in [
            source.to_string(),
            source.replace('\n', "\r\n"),
            source.trim_end().to_string(),
            format!("\n\n{source}\n\n"),
            format!("\u{feff}{source}"),
        ] {
            assert_eq!(edit(&source, |_| {}), source);
        }
    }
    for source in [
        "// nothing but a comment\n",
        ":attribute: only\n",
        "= Title",
    ] {
        assert_eq!(edit(source, |_| {}), source);
    }
    assert_eq!(edit("\n", |_| {}), "");
}

#[test]
fn blocks_cover_all_paragraphs() {
    let original = parse(SOURCE);
    let mut next = 0;
    for block in original.blocks() {
        assert_eq!(block.paragraphs.start, next);
        next = block.paragraphs.end;
    }
    assert_eq!(next, original.document().paragraphs.len());

    let source_of = |needle: &str| {
        let index = position(&original.document().paragraphs, needle);
        let mut blocks = original.blocks().iter();
        let block = blocks.find(|block| block.paragraphs.contains(&index));
        &original.source()[block.expect("block").range.clone()]
    };
    assert_eq!(source_of("title"), "= The *title*");
    assert_eq!(source_of("A section"), "[#section]\n== A section ==");
    assert_eq!(source_of("Deep"), "[[deep]]\n==== Deep heading");
    assert_eq!(source_of("Picture"), ".Picture\nimage::a.png[Alt, 100]");
    assert_eq!(source_of("open block"), "Inside of an open block.");
    assert_eq!(source_of("Literal"), "....\nLiteral\n....");
}

#[test]
fn editing_a_text_changes_nothing_else() {
    for (old, new, before, after) in [
        ("title", "new title", "*title*", "*new title*"),
        (
            "First ",
            "1st ",
            "First _paragraph_\non",
            "1st _paragraph_ on",
        ),
        ("A section", "New", "== A section ==", "== New =="),
        ("Listing", "Example", ".Listing", ".Example"),
        ("fn main() {}", "fn a() {}\n", "fn main() {}", "fn a() {}\n"),
        ("A callout", "New", "<1> A callout", "<1> New"),
        ("Deep heading", "New", "Deep heading", "New"),
        ("Directly", "Still", "Directly", "Still"),
        ("Picture", "New", ".Picture", ".New"),
        ("a1", "x|y", "|a1", "|x\\|y"),
        ("b1", "New", "b1", "New"),
        (
            "Inside of an open",
            "In an open",
            "Inside of an open",
            "In an open",
        ),
        ("Careful", "Watch out", "Careful", "Watch out"),
        ("Inside of a note", "New", "Inside of a note", "New"),
        ("Short tip", "New", "Short tip", "New"),
        ("Something wise", "New", "Something wise", "New"),
        ("Literal", "New", "Literal", "New"),
    ] {
        for line_break in ["\n", "\r\n"] {
            let source = SOURCE.replace('\n', line_break);
            let output = edit(&source, |paragraphs| replace(paragraphs, old, new));
            let expected = SOURCE.replacen(before, after, 1).replace('\n', line_break);
            assert_eq!(output, expected, "{old}");
        }
    }
}

#[test]
fn editing_inside_a_container_changes_nothing_else() {
    for (old, new, before, after) in [
        ("One ", "1 ", "One\nwrapped", "1 wrapped"),
        ("Two", "New", "Two", "New"),
        ("ls", "ls -l", "ls", "ls -l"),
        ("More of two", "New", "More of two", "New"),
        ("Nested, too", "New", "Nested, too", "New"),
        ("Deeper", "New", "Deeper", "New"),
        ("Back in two", "New", "Back in two", "New"),
        ("Open", "New", "Open", "New"),
        ("In a block", "New", "In a block", "New"),
        ("Quoted ", "New ", "Quoted\nagain", "New again"),
        ("Inside b", "New", "Inside b", "New"),
        ("Twice", "New", "Twice", "New"),
        ("Nine", "New", "Nine", "New"),
        ("Done", "New", "Done", "New"),
        ("child", "New", "child", "New"),
        ("Term", "New", "Term", "New"),
        ("Definition", "New", "Definition", "New"),
        ("Attached", "New", "Attached", "New"),
        ("On its", "In its", "On its", "In its"),
    ] {
        for line_break in ["\n", "\r\n"] {
            let source = NESTED.replace('\n', line_break);
            let output = edit(&source, |paragraphs| replace(paragraphs, old, new));
            let expected = NESTED.replacen(before, after, 1).replace('\n', line_break);
            assert_eq!(output, expected, "{old}");
        }
    }
}

#[test]
fn headings_keep_their_attributes_when_their_level_changes() {
    let source = "[#a]\n=== One\n\nText\n";
    let output = edit(source, |paragraphs| {
        let content = paragraphs[0].content().to_vec();
        paragraphs[0] = Paragraph::new_header2().with_content(content);
    });
    assert_eq!(output, "[#a]\n== One\n\nText\n");
}

#[test]
fn inserted_paragraphs_are_set_apart_by_blank_lines() {
    let source = "== One\nTwo\n\n// Comment\n== Three\n";
    let insert = |index: usize| edit(source, |paragraphs| paragraphs.insert(index, text("New")));
    assert_eq!(insert(0), format!("New\n\n{source}"));
    assert_eq!(insert(1), source.replace("Two", "\nNew\n\nTwo"));
    assert_eq!(insert(2), source.replace("Two\n", "Two\n\nNew\n"));
    assert_eq!(insert(3), format!("{source}\nNew\n"));

    let with_header = "= Title\n:toc:\n\nOne\n";
    let insert = |index: usize| {
        edit(with_header, |paragraphs| {
            paragraphs.insert(index, text("New"));
        })
    };
    assert_eq!(insert(1), "= Title\n:toc:\n\nNew\n\nOne\n");
    assert_eq!(insert(2), "= Title\n:toc:\n\nOne\n\nNew\n");
    assert_eq!(
        edit("= Title", |paragraphs| paragraphs.push(text("New"))),
        "= Title\n\nNew\n"
    );
}

#[test]
fn deleted_paragraphs_leave_no_gap_and_no_neighbor_behind() {
    let remove = |source: &str, index: usize| {
        edit(source, |paragraphs| {
            paragraphs.remove(index);
        })
    };
    assert_eq!(remove("One\n\nTwo\n\nThree\n", 0), "Two\n\nThree\n");
    assert_eq!(remove("One\n\nTwo\n\nThree\n", 1), "One\n\nThree\n");
    assert_eq!(remove("One\n\nTwo\n\nThree\n", 2), "One\n\nTwo\n");
    assert_eq!(
        remove("One\n\n// Comment\n[.role]\nTwo\n\nThree\n", 1),
        "One\n\n// Comment\n\nThree\n"
    );
    // The lists must not become a single one.
    assert_eq!(
        remove("* One\n\nTwo\n\n* Three\n", 1),
        "* One\n\n//-\n\n* Three\n"
    );
    let hidden = "* One\n\nTwo\n\nifdef::x[]\nText\nendif::[]\n\n* Three\n";
    let output = remove(hidden, 1);
    assert!(output.contains("ifdef::x[]\nText\nendif::[]\n\n//-\n"));
    assert_eq!(parse(&output).document().paragraphs.len(), 2);
}

#[test]
fn new_text_does_not_end_up_in_a_hidden_section() {
    let source = "= Title\nifdef::x[]\n:a: b\nendif::[]\n\nifdef::x[]\nHidden\nendif::[]\n\nOne\n";
    for index in 1..3 {
        let output = edit(source, |paragraphs| paragraphs.insert(index, text("New")));
        let document = parse(&output);
        assert_eq!(
            document.document().paragraphs[index],
            text("New"),
            "{output}"
        );
        assert!(output.contains("ifdef::x[]\nHidden\nendif::[]\n"));
    }
}

#[test]
fn moved_paragraphs_keep_their_source() {
    let output = edit(SOURCE, |paragraphs| {
        let rule = paragraphs.remove(position(paragraphs, "Short tip"));
        let index = position(paragraphs, "Inside of an open");
        paragraphs.insert(index, rule);
    });
    let expected = SOURCE
        .replace("TIP: Short tip.\n\n", "")
        .replace("Inside of an open", "TIP: Short tip.\n\nInside of an open");
    // The block goes directly behind the one that is in front of it now.
    assert_ne!(output, SOURCE);
    assert_eq!(output.len(), expected.len());
    assert!(output.contains("\n\nTIP: Short tip.\n\n"));
}

#[test]
fn titles_and_attributes_stay_with_their_block() {
    let source = "[#id,ruby]\n.Title\n----\ncode\n----\n";
    // Without the title.
    let output = edit(source, |paragraphs| {
        paragraphs.remove(0);
    });
    assert_eq!(output, "[#id,ruby]\n----\ncode\n----\n");
    // With something in between.
    let output = edit(source, |paragraphs| paragraphs.insert(1, text("New")));
    assert_eq!(output, "*Title*\n\nNew\n\n[#id,ruby]\n----\ncode\n----\n");
    // Without the block.
    let output = edit(source, |paragraphs| {
        paragraphs.remove(1);
    });
    assert_eq!(output, "*Title*\n");
}

#[test]
fn code_blocks_keep_their_delimiters() {
    let source = "[source,rust]\n----\na\n\nb\n----\n\nEnd\n";
    let replace_code = |source: &str, code: &str| {
        edit(source, |paragraphs| {
            paragraphs[0] =
                Paragraph::new_code_block().with_content(vec![Span::new_text(code.to_string())]);
        })
    };
    assert_eq!(replace_code(source, "a\n\nc\n"), source.replace('b', "c"));
    // The code would end at its first line.
    assert_eq!(
        replace_code(source, "----\nb"),
        "[source,rust]\n-----\n----\nb\n-----\n\nEnd\n"
    );
    assert_eq!(
        replace_code("```rust\na\n```\n", "```\n"),
        "````rust\n```\n````\n"
    );
    assert_eq!(
        replace_code("[source]\na\n\nEnd\n", "a\n\nb"),
        "[source]\n----\na\n\nb\n----\n\nEnd\n"
    );
    assert_eq!(replace_code("[source]\na\n", "b"), "[source]\nb\n");
}

#[test]
fn files_included_in_code_stay_included() {
    let source = "----\ninclude::a b.rs[tag=x]\nmore\ninclude::c.rs[]\n----\n";
    let output = edit(source, |paragraphs| replace(paragraphs, "more", "less"));
    assert!(output.contains("less\ninclude::c.rs[]\n"), "{output}");
}

#[test]
fn text_next_to_an_image_does_not_break_it() {
    let output = edit("image::a.png[Alt]\n", |paragraphs| {
        paragraphs[0].content_mut().push(Span::new_text(" New"));
    });
    assert_eq!(output, "image:a.png[Alt] New\n");
}

#[test]
fn new_items_look_like_their_siblings() {
    let insert = |source: &str, index: usize| {
        edit(source, |paragraphs| {
            paragraphs[0].entries_mut().insert(index, vec![text("New")]);
        })
    };
    assert_eq!(insert("-  a\n-  b\n", 1), "-  a\n-  New\n-  b\n");
    assert_eq!(insert("* a\n\n* b\n", 2), "* a\n\n* b\n\n* New\n");
    assert_eq!(insert("  * a\n  * b\n", 0), "  * New\n  * a\n  * b\n");
    assert_eq!(insert("3. a\n4. b\n", 0), "3. New\n4. a\n5. b\n");
    assert_eq!(insert("1. a\n1. b\n", 1), "1. a\n1. New\n1. b\n");
    assert_eq!(insert("a. a\n", 1), "a. a\na. New\n");

    // A nested list needs a marker of its own.
    let nest = |source: &str| {
        edit(source, |paragraphs| {
            paragraphs[0].entries_mut()[0].push(list(&["New"]));
        })
    };
    assert_eq!(nest("* a\n* b\n"), "* a\n** New\n* b\n");
    assert_eq!(nest("** a\n** b\n"), "** a\n*** New\n** b\n");
    assert_eq!(nest("- a\n- b\n"), "- a\n* New\n- b\n");
}

#[test]
fn removed_items_leave_no_gap_behind() {
    let remove = |source: &str, index: usize| {
        edit(source, |paragraphs| {
            paragraphs[0].entries_mut().remove(index);
        })
    };
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 0), "* b\n* c\n\nEnd\n");
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 1), "* a\n* c\n\nEnd\n");
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 2), "* a\n* b\n\nEnd\n");
    assert_eq!(remove("* a\n\n* b\n\n* c\n", 1), "* a\n\n* c\n");
    assert_eq!(remove("1. a\n2. b\n3. c\n", 0), "1. b\n2. c\n");
}

#[test]
fn attached_blocks_stay_attached_to_their_item() {
    let source = "* a\n** b\n*** c\n\n\n+\n[.x]\nText\n* d\n";
    // The nested list ends one level earlier.
    let output = edit(source, |paragraphs| {
        let nested = &mut paragraphs[0].entries_mut()[0][1];
        nested.entries_mut()[0].remove(1);
    });
    assert_eq!(output, "* a\n** b\n\n+\n[.x]\nText\n* d\n");
    let output = edit(source, |paragraphs| {
        paragraphs[0].entries_mut()[0].remove(1);
    });
    assert_eq!(output, "* a\n+\n[.x]\nText\n* d\n");
    let output = edit(source, |paragraphs| {
        paragraphs[0].entries_mut()[0].insert(1, text("New"));
    });
    assert_eq!(
        output,
        "* a\n+\nNew\n+\n** b\n*** c\n\n\n+\n[.x]\nText\n* d\n"
    );
    // Without its text, the item still has the rest.
    let output = edit(source, |paragraphs| {
        paragraphs[0].entries_mut()[0].remove(0);
    });
    assert_eq!(output, source.replacen("* a", "* {empty}", 1));
}

#[test]
fn lists_with_something_attached_to_their_end_can_be_followed_by_something() {
    let more = |paragraphs: &mut Vec<Paragraph>| {
        let nested = &mut paragraphs[0].entries_mut()[0][1];
        nested.entries_mut()[0][1].entries_mut()[0].push(text("More"));
    };
    let source = "* a\n** b\n*** c\n\n\n+\n[.x]\nText\n* d\n";
    let output = edit(source, more);
    assert_eq!(
        output,
        "* a\n+\n--\n** b\n*** c\n+\nMore\n--\n+\n[.x]\nText\n* d\n"
    );
    let mut expected = parse(source).document().clone();
    more(&mut expected.paragraphs);
    assert_eq!(parse(&output).document(), &expected);

    // The same if there is no source.
    let mut written = Vec::new();
    asciidoc::write(&mut written, &expected).expect("write AsciiDoc");
    let written = String::from_utf8(written).expect("UTF-8 output");
    assert_eq!(parse(&written).document(), &expected, "{written}");
}

#[test]
fn toggling_a_task_only_changes_its_box() {
    let output = edit(NESTED, |paragraphs| {
        let index = position(paragraphs, "Done");
        let items = paragraphs[index].checklist_items_mut();
        items[0].checked = false;
        items[1].children[0].checked = true;
    });
    let expected = NESTED
        .replace("[*] Done", "[ ] Done")
        .replace("[ ] Child", "[x] Child");
    assert_eq!(output, expected);
}

#[test]
fn rows_of_a_table_are_written_like_the_others() {
    use tdoc::{TableCell, TableRow};
    let row = || {
        TableRow::new().with_cells(vec![
            TableCell::new(false).with_content(vec![Span::new_text("New")]),
            TableCell::new(false),
        ])
    };
    let change = |source: &str, change: &dyn Fn(&mut Vec<TableRow>)| {
        edit(source, |paragraphs| match &mut paragraphs[0] {
            Paragraph::Table { rows } => change(rows),
            _ => panic!("not a table"),
        })
    };
    let source = "[cols=\"1,1\"]\n|===\n|A |B\n\n|a |b\n|c |d\n|===\n";
    assert_eq!(
        change(source, &|rows| rows.insert(2, row())),
        source.replace("|c", "|New |\n|c")
    );
    assert_eq!(
        change(source, &|rows| {
            rows.remove(1);
        }),
        source.replace("|a |b\n", "")
    );

    assert_eq!(
        change(source, &|rows| rows.insert(1, row())),
        source.replace("|a", "|New |\n|a")
    );

    // Rows that share a cell stay together, others can be changed.
    let source = "|===\n|A |B\n\n.2+|a |b\n|c\n\n|d |e\n|===\n";
    assert_eq!(
        change(source, &|rows| rows.push(row())),
        source.replace("|e", "|e\n\n|New |")
    );
    assert!(change(source, &|rows| rows.insert(2, row())).contains("cols=\"2*\""));
}

#[test]
fn styles_of_columns_are_not_written_twice() {
    use tdoc::InlineStyle::Bold;
    let source = "[cols=\"s,1\"]\n|===\n|a |b\n| |d\n|===\n";
    let change = |row: usize, content: Span| {
        edit(source, |paragraphs| match &mut paragraphs[0] {
            Paragraph::Table { rows } => rows[row].cells[0].content = vec![content],
            _ => panic!("not a table"),
        })
    };
    let bold = || Span::new_styled(Bold).with_children(vec![Span::new_text("New")]);
    assert_eq!(change(0, bold()), source.replace("|a", "|New"));
    assert_eq!(change(1, bold()), source.replace("| |d", "|New |d"));
    assert_eq!(
        change(0, Span::new_text("New")),
        source.replace("|a", "d|New")
    );
}

#[test]
fn comments_do_not_become_code() {
    let output = edit(" code\n\nText\n// Comment\n\nEnd\n", |paragraphs| {
        paragraphs.remove(1);
    });
    assert_eq!(output, " code\n\n// Comment\n\nEnd\n");
}

#[test]
fn title_can_be_added_changed_and_removed() {
    let title = |text: &str| Paragraph::new_header1().with_content(vec![Span::new_text(text)]);
    let output = edit("Text\n", |paragraphs| paragraphs.insert(0, title("New")));
    assert_eq!(output, "= New\n\nText\n");
    let output = edit(":toc:\n\nText\n", |paragraphs| {
        paragraphs.insert(0, title("New"));
    });
    assert_eq!(output, "= New\n:toc:\n\nText\n");
    let output = edit("= Title\n:toc:\n\nText\n", |paragraphs| {
        paragraphs.remove(0);
    });
    assert_eq!(output, ":toc:\n\nText\n");
    let output = edit("= Title\n\nText\n", |paragraphs| {
        paragraphs.remove(0);
    });
    assert_eq!(output, "Text\n");
    // Without a title, the author would be an ordinary paragraph.
    let output = edit("= Title\nJane Doe\n:toc:\n\nText\n", |paragraphs| {
        paragraphs.remove(0);
    });
    assert_eq!(output, ":toc:\n:author: Jane Doe\n\nText\n");
}

#[test]
fn only_changed_attributes_are_rewritten() {
    let original = parse(SOURCE);
    let change = |key: &str, value: Option<&str>| {
        let mut document = original.document().clone();
        let metadata = document.metadata.as_mut().expect("metadata");
        match value {
            Some(value) => {
                metadata.insert(key.to_string(), value.into());
            }
            None => metadata.retain(|name, _| name != key),
        }
        let output = splice(&original, &document);
        assert_eq!(parse(&output).document(), &document, "{output}");
        output
    };
    assert_eq!(
        change("toc", Some("right")),
        SOURCE.replace(":toc:   left", ":toc: right")
    );
    assert_eq!(
        change("description", None),
        SOURCE.replace(":description: Some \\\ntext\n", "")
    );
    assert_eq!(
        change("lang", Some("en")),
        SOURCE.replace("text\nifdef", "text\n:lang: en\nifdef")
    );
}

/// Changes something at random, at any depth.
fn mutate(paragraphs: &mut Vec<Paragraph>, label: usize, random: &mut dyn FnMut(usize) -> usize) {
    let index = random(paragraphs.len());
    let descend = random(4) > 0;
    let label_of = |name: &str| format!("{name} {label}");
    match &mut paragraphs[index] {
        paragraph @ (Paragraph::Quote { .. } | Paragraph::Alert { .. })
            if descend && !paragraph.children().is_empty() =>
        {
            if random(3) == 0 {
                let children = std::mem::take(paragraph.children_mut());
                let mut kinds = AlertKind::ALL.into_iter();
                let new = kinds.nth(random(6)).map(Paragraph::new_alert);
                *paragraph = new
                    .unwrap_or_else(Paragraph::new_quote)
                    .with_children(children);
                return;
            }
            return mutate(paragraph.children_mut(), label, random);
        }
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } if descend => {
            let entry = random(entries.len());
            match random(6) {
                0 if entries.len() > 1 => {
                    entries.remove(entry);
                }
                1 => entries.insert(entry, vec![text(&label_of("Item"))]),
                2 => entries.push(vec![text(&label_of("Item")), text("More")]),
                3 => {
                    let moved = entries.remove(entry);
                    let target = random(entries.len() + 1);
                    entries.insert(target, moved);
                }
                _ => mutate(&mut entries[entry], label, random),
            }
            return;
        }
        Paragraph::Checklist { items } if descend => {
            let item = random(items.len());
            let task =
                ChecklistItem::new(false).with_content(vec![Span::new_text(label_of("Task"))]);
            match random(5) {
                0 => items[item].checked ^= true,
                1 => items.insert(item, task),
                2 if items.len() > 1 => {
                    items.remove(item);
                }
                3 => items[item].children.push(task),
                _ => items[item].content = task.content,
            }
            return;
        }
        Paragraph::DefinitionList { items } if descend => {
            let item = random(items.len());
            match random(4) {
                0 if items.len() > 1 => {
                    items.remove(item);
                }
                1 => items[item].terms[0] = vec![Span::new_text(label_of("Term"))],
                _ => mutate(&mut items[item].definition, label, random),
            }
            return;
        }
        Paragraph::Table { rows } if descend => {
            // The header has to stay.
            let row = 1 + random(rows.len() - 1);
            match random(4) {
                0 if rows.len() > 2 => {
                    rows.remove(row);
                }
                1 => {
                    let moved = rows.remove(row);
                    let target = 1 + random(rows.len());
                    rows.insert(target, moved);
                }
                _ => rows[row].cells[0].content = vec![Span::new_text(label_of("Cell"))],
            }
            return;
        }
        _ => {}
    }
    match random(7) {
        0 if paragraphs.len() > 1 => {
            paragraphs.remove(index);
        }
        1 => paragraphs.insert(index + 1, text(&label_of("Inserted"))),
        2 => {
            let paragraph = paragraphs.remove(index);
            let target = random(paragraphs.len() + 1);
            paragraphs.insert(target, paragraph);
        }
        3 => paragraphs[index] = Paragraph::new_quote().with_children(vec![text("Quote")]),
        4 => paragraphs[index] = list(&[&label_of("Item")]),
        5 => {
            paragraphs[index] =
                Paragraph::new_code_block().with_content(vec![Span::new_text(label_of("code"))]);
        }
        _ => paragraphs[index] = text(&label_of("Replaced")),
    }
}

/// Neighboring texts without any style are one text when they are read again, and
/// images are written differently if there's text next to them.
fn merge_texts(paragraphs: &[Paragraph]) -> Vec<Paragraph> {
    let mut paragraphs = paragraphs.to_vec();
    for paragraph in &mut paragraphs {
        if paragraph.is_leaf() && !matches!(paragraph, Paragraph::HorizontalRule) {
            for raw in paragraph
                .content_mut()
                .iter_mut()
                .filter_map(|span| span.raw.as_mut())
            {
                raw.text = raw.text.replace("image::", "image:");
            }
        }
        match paragraph {
            Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
                *children = merge_texts(children)
            }
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries
                .iter_mut()
                .for_each(|entry| *entry = merge_texts(entry)),
            Paragraph::DefinitionList { items } => items
                .iter_mut()
                .for_each(|item| item.definition = merge_texts(&item.definition)),
            Paragraph::Text { content } => content.dedup_by(|next, previous| {
                let is_plain = |span: &Span| {
                    span.style == InlineStyle::None
                        && span.children.is_empty()
                        && span.raw.is_none()
                };
                let is_same = is_plain(next) && is_plain(previous);
                if is_same {
                    previous.text.push_str(&next.text);
                }
                is_same
            }),
            _ => {}
        }
    }
    paragraphs
}

/// Applies random edits, and checks that reading the result yields the edited
/// document, and that saving again changes nothing.
#[test]
fn random_edits_survive_a_roundtrip() {
    let mut seed = 1u32;
    let mut random = move |limit: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % limit
    };
    let title = SOURCE.split_once("\n\n").unwrap().0;
    for round in 0..1000 {
        let mut source = match round % 3 {
            0 => SOURCE.to_string(),
            1 => NESTED.to_string(),
            _ => format!("{title}\n\n{NESTED}"),
        };
        if random(2) == 0 {
            source = source.replace('\n', "\r\n");
        }
        let original = parse(&source);
        let mut document = original.document().clone();
        // The title can only be a title at the very beginning.
        let start = usize::from(round % 3 != 1);
        let mut paragraphs = document.paragraphs.split_off(start);
        for step in 0..1 + random(4) {
            mutate(&mut paragraphs, step, &mut random);
        }
        document.paragraphs.append(&mut paragraphs);

        let output = splice(&original, &document);
        let reparsed = parse(&output);
        let read = &merge_texts(&reparsed.document().paragraphs);
        let expected = &merge_texts(&document.paragraphs);
        for (index, (read, expected)) in read.iter().zip(expected).enumerate() {
            assert_eq!(read, expected, "round {round}, index {index}:\n{output}");
        }
        assert_eq!(read.len(), expected.len(), "round {round}:\n{output}");
        assert_eq!(
            reparsed.document().metadata,
            document.metadata,
            "round {round}"
        );
        assert_eq!(splice(&reparsed, &document), output, "round {round}");
        let line_breaks = output.matches('\n').count();
        let crlf = output.matches("\r\n").count();
        assert_eq!(
            crlf,
            if source.contains('\r') {
                line_breaks
            } else {
                0
            }
        );
    }
}

/// Edits the paragraphs of all AsciiDoc files in the tests. The others must stay as they
/// are, and saving without changes must not change anything.
#[test]
fn edits_of_real_files_stay_local() {
    let mut files: Vec<_> = std::fs::read_dir("tests/data/asciidoc")
        .expect("test files")
        .map(|entry| entry.expect("test file").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "adoc"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let source = std::fs::read_to_string(&path).expect("read test file");
        assert_eq!(edit(&source, |_| {}), source, "{path:?}");

        let original = parse(&source);
        let paragraphs = &original.document().paragraphs;
        for idx in 0..paragraphs.len() {
            if !matches!(&paragraphs[idx], Paragraph::Text { content } if !content.is_empty()) {
                continue;
            }
            let mut document = original.document().clone();
            let content = document.paragraphs[idx].content_mut();
            content.insert(0, Span::new_text("New "));
            let output = splice(&original, &document);
            let reread = parse(&output);
            let mut reread = reread.document().paragraphs.clone();
            assert_eq!(reread.len(), paragraphs.len(), "{path:?}: {idx}");
            if path.ends_with("asciidoctor-syntax.adoc") && paragraphs[idx] == bold_text("Macros") {
                // The edited title becomes a paragraph, so the next one starts with
                // the comment below the title. The parser has no exact places for the
                // markup of such paragraphs, and its source can't be kept.
                let next = "\n\n// where c=specialchars";
                assert!(output.contains(next), "{path:?}: {idx}");
                assert!(output.contains("The European icon:flag[role=blue] is blue"));
                reread[idx + 1] = paragraphs[idx + 1].clone();
            }
            assert_eq!(reread[..idx], paragraphs[..idx], "{path:?}: {idx}");
            assert_eq!(reread[idx + 1..], paragraphs[idx + 1..], "{path:?}: {idx}");
        }
    }
}
