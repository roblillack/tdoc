use std::io::Cursor;

use tdoc::{
    markdown, AlertKind, Alignment, Document, Paragraph, SourceDocument, Span, TableCell, TableRow,
};

/// One of everything the document model can't represent.
const SOURCE: &str = "\
---
title:   \"Spacing and quotes\"   # and a comment
---

Setext title
============

See [the docs][ref] and *this*.

```rust
fn main() {}
```

<details>
<summary>More</summary>

Hidden *text*.

</details>

![logo](logo.png \"Title\")

#### Deep heading
Directly below.

3) three
4) four

* a

  loose
* b

| a | b |
|:--|--:|
| 1 | 2 |

<!-- toc -->



An empty paragraph above.
***

    indented code

[ref]: https://example.com \"Ex\"

> quoted
lazily
";

fn parse(source: &str) -> SourceDocument {
    markdown::parse_with_source(Cursor::new(source)).expect("parse Markdown")
}

fn splice(original: &SourceDocument, document: &Document) -> String {
    let mut output = Vec::new();
    markdown::write_spliced(&mut output, original, document).expect("write Markdown");
    String::from_utf8(output).expect("UTF-8 output")
}

fn edit(source: &str, edit: impl FnOnce(&mut Vec<Paragraph>)) -> String {
    let original = parse(source);
    let mut document = original.document().clone();
    edit(&mut document.paragraphs);
    splice(&original, &document)
}

fn text(content: &str) -> Paragraph {
    Paragraph::new_text().with_content(vec![Span::new_text(content)])
}

fn position(paragraphs: &[Paragraph], needle: &str) -> usize {
    paragraphs
        .iter()
        .position(|paragraph| format!("{paragraph:?}").contains(needle))
        .unwrap_or_else(|| panic!("no paragraph contains {needle:?}"))
}

#[test]
fn unchanged_document_is_byte_identical() {
    let sources = [
        SOURCE.to_string(),
        SOURCE.replace('\n', "\r\n"),
        SOURCE.trim_end().to_string(),
        format!("\n\n{SOURCE}\n\n"),
        "<!-- nothing but a comment -->\n".to_string(),
        "\n".to_string(),
        String::new(),
    ];
    for source in sources {
        let expected = if source.trim().is_empty() {
            ""
        } else {
            &source
        };
        assert_eq!(edit(&source, |_| {}), expected);
    }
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
        let block = &original.blocks()[index];
        &original.source()[block.range.clone()]
    };
    assert_eq!(source_of("Setext"), "Setext title\n============");
    assert_eq!(source_of("indented code"), "    indented code");
    assert_eq!(source_of("loose"), "* a\n\n  loose\n* b");
}

#[test]
fn editing_a_paragraph_changes_nothing_else() {
    for (needle, before, after) in [
        (
            "docs",
            "See [the docs][ref] and *this*.\n",
            "New See [the docs](https://example.com) and _this_.\n",
        ),
        (
            "Setext",
            "Setext title\n============\n",
            "# New Setext title\n",
        ),
        ("Directly", "Directly below.\n", "New Directly below.\n"),
        ("Deep", "Deep heading", "New Deep heading"),
        ("empty paragraph", "An empty", "New An empty"),
    ] {
        let output = edit(SOURCE, |paragraphs| {
            let index = position(paragraphs, needle);
            paragraphs[index]
                .content_mut()
                .insert(0, Span::new_text("New "));
        });
        assert_eq!(output, SOURCE.replace(before, after), "{needle}");
    }
}

#[test]
fn paragraph_below_a_definition_list_is_not_part_of_it() {
    let source = "Term\n: Definition\n\nBelow\n\nEnd\n";
    let output = edit(source, |paragraphs| {
        let index = position(paragraphs, "Term");
        paragraphs.remove(index);
    });
    assert_eq!(output, "Below\n\nEnd\n");
}

#[test]
fn definitions_below_a_list_are_not_part_of_it() {
    let source = "- One [ref]\n-\n\n[ref]: https://example.com\n";
    let output = edit(source, |paragraphs| paragraphs[0] = text("Two"));
    assert_eq!(output, "Two\n\n[ref]: https://example.com\n");
}

#[test]
fn html_directly_below_text_does_not_join_it_when_edited() {
    let source = "One\n<div>\n\nTwo\n";
    let output = edit(source, |paragraphs| paragraphs[1] = text("New"));
    assert_eq!(output, "One\n\nNew\n\nTwo\n");
}

#[test]
fn neighboring_lists_stay_apart() {
    let source = "* One\n\n- Two\n\nText\n\n+ Three\n";
    let list = |item: &str| Paragraph::new_unordered_list().with_entries(vec![vec![text(item)]]);
    let output = edit(source, |paragraphs| paragraphs[0] = list("New"));
    assert_eq!(output, source.replace("One", "New"));
    let output = edit(source, |paragraphs| paragraphs.insert(1, list("New")));
    assert_eq!(
        output,
        source.replace("- Two", "- New\n\n<!-- -->\n\n- Two")
    );
    let output = edit(source, |paragraphs| {
        paragraphs.remove(2);
    });
    assert_eq!(output, "* One\n\n- Two\n\n+ Three\n");
}

#[test]
fn line_breaks_follow_the_source() {
    let output = edit("One\r\n\r\nTwo\r\n", |paragraphs| {
        paragraphs[1] =
            Paragraph::new_unordered_list().with_entries(vec![vec![text("a")], vec![text("b")]]);
        paragraphs.push(text("Three"));
    });
    assert_eq!(output, "One\r\n\r\n- a\r\n- b\r\n\r\nThree\r\n");
}

#[test]
fn inserted_paragraphs_are_set_apart_by_blank_lines() {
    let source = "# One\nTwo\n# Three\n";
    let insert = |index: usize| edit(source, |paragraphs| paragraphs.insert(index, text("New")));
    assert_eq!(insert(0), "New\n\n# One\nTwo\n# Three\n");
    assert_eq!(insert(1), "# One\n\nNew\n\nTwo\n# Three\n");
    assert_eq!(insert(2), "# One\nTwo\n\nNew\n\n# Three\n");
    assert_eq!(insert(3), "# One\nTwo\n# Three\n\nNew\n");

    let front_matter = "---\ntitle: X\n---\n# One\n";
    assert_eq!(
        edit(front_matter, |paragraphs| paragraphs.insert(0, text("New"))),
        "---\ntitle: X\n---\n\nNew\n\n# One\n"
    );
    assert_eq!(
        edit("One", |paragraphs| paragraphs.push(text("New"))),
        "One\n\nNew\n"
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
    // The text around the heading must not become one paragraph.
    assert_eq!(remove("One\n# Two\nThree\n", 1), "One\n\nThree\n");
    assert_eq!(remove("One\n\n\n\nTwo\n", 1), "One\n\nTwo\n");
    assert_eq!(
        remove("One\n\nTwo\n\n[ref]: https://example.com\n\nThree\n", 1),
        "One\n\n[ref]: https://example.com\n\nThree\n"
    );
}

#[test]
fn moved_paragraphs_keep_their_source() {
    let output = edit(SOURCE, |paragraphs| {
        let list = paragraphs.remove(position(paragraphs, "loose"));
        let index = position(paragraphs, "Setext");
        paragraphs.insert(index, list);
    });
    let list = "* a\n\n  loose\n* b\n\n";
    assert_eq!(
        output,
        SOURCE
            .replace(list, "")
            .replace("Setext title", &format!("{list}Setext title"))
    );
}

#[test]
fn indented_block_is_not_pulled_into_a_new_list() {
    let source = "One\n\n    code\n";
    let output = edit(source, |paragraphs| {
        paragraphs[0] = Paragraph::new_unordered_list().with_entries(vec![vec![text("One")]]);
    });
    assert_eq!(output, "- One\n\n<!-- -->\n\n    code\n");
    assert_eq!(parse(&output).document().paragraphs.len(), 2);
}

#[test]
fn front_matter_is_only_rewritten_when_changed() {
    let original = parse(SOURCE);
    let mut document = original.document().clone();
    let metadata = document.metadata.as_mut().expect("front matter");
    metadata.insert("draft".to_string(), true.into());
    let output = splice(&original, &document);
    assert!(output.starts_with("---\ntitle: Spacing and quotes\ndraft: true\n---\n\nSetext"));
    assert!(output.ends_with(SOURCE.split_once("Setext").unwrap().1));
}

#[test]
fn empty_paragraphs_at_the_end_do_not_pile_up() {
    let mut source = "One\n".to_string();
    for _ in 0..3 {
        source = edit(&source, |paragraphs| paragraphs.push(Paragraph::new_text()));
    }
    assert_eq!(source, "One\n");
}

/// Applies random edits, and checks that reading the result yields the edited
/// document, that text outside of it is still there, and that saving again
/// changes nothing.
#[test]
fn random_edits_survive_a_roundtrip() {
    let mut seed = 1u32;
    let mut random = move |limit: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % limit
    };

    let mut checked = 0;
    for round in 0..2000 {
        let source = if round % 2 == 0 {
            SOURCE.to_string()
        } else {
            SOURCE.replace('\n', "\r\n")
        };
        let original = parse(&source);
        let mut document = original.document().clone();
        let paragraphs = &mut document.paragraphs;
        for step in 0..1 + random(5) {
            let index = random(paragraphs.len());
            match random(7) {
                0 => {
                    paragraphs.remove(index);
                }
                1 => paragraphs.insert(index, text(&format!("Inserted {step}"))),
                2 => paragraphs.insert(index, Paragraph::new_text()),
                3 => {
                    let paragraph = paragraphs.remove(index);
                    let target = random(paragraphs.len() + 1);
                    paragraphs.insert(target, paragraph);
                }
                4 => {
                    paragraphs[index] = Paragraph::new_header2()
                        .with_content(vec![Span::new_text(format!("Heading {step}"))]);
                }
                5 => {
                    paragraphs[index] = Paragraph::new_unordered_list()
                        .with_entries(vec![vec![text(&format!("Item {step}"))]]);
                }
                _ => paragraphs[index] = text(&format!("Replaced {step}")),
            }
        }
        // Markdown can't express an empty paragraph at either end.
        let blank = Paragraph::new_text();
        if paragraphs.first() == Some(&blank) || paragraphs.last() == Some(&blank) {
            continue;
        }
        checked += 1;

        let output = splice(&original, &document);
        let reparsed = parse(&output);
        let (read, expected) = (&reparsed.document().paragraphs, &document.paragraphs);
        for (index, (read, expected)) in read.iter().zip(expected).enumerate() {
            assert_eq!(read, expected, "round {round}, index {index}:\n{output}");
        }
        assert_eq!(read.len(), expected.len(), "round {round}:\n{output}");
        for kept in [
            "<!-- toc -->",
            "[ref]: https://example.com \"Ex\"",
            "# and a comment",
        ] {
            assert!(
                output.contains(kept),
                "round {round} lost {kept}:\n{output}"
            );
        }
        assert_eq!(splice(&reparsed, &document), output, "round {round}");
    }
    assert!(checked > 1000, "only {checked} documents were checked");
}

/// Containers whose parts all have something that would not survive a rewrite.
const NESTED: &str = "\
*   One
    lazily *wrapped*
*   Two

    More of two

    ```sh
    ls
    ```

        indented
*   Three
    + Nested
    + Nested, too
      1) Deep
      2) Deeper

> Quoted
lazily
>
> * Inside *a*
> * Inside b
>
>   > Twice

8. Eight
9. Nine

   Second
10. Ten

- [X] Done
- [ ]  Open
  - [ ] Child
  - [X] Other *child*
";

#[test]
fn unchanged_containers_are_byte_identical() {
    assert_eq!(edit(NESTED, |_| {}), NESTED);
}

/// Edits the text of the first leaf that contains `needle`.
fn edit_text(paragraphs: &mut [Paragraph], needle: &str, new: &str) -> bool {
    fn edit_item(item: &mut tdoc::ChecklistItem, needle: &str, new: &str) -> bool {
        if format!("{:?}", item.content).contains(needle) {
            item.content = vec![Span::new_text(new)];
            return true;
        }
        let mut children = item.children.iter_mut();
        children.any(|child| edit_item(child, needle, new))
    }
    paragraphs.iter_mut().any(|paragraph| match paragraph {
        Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
            edit_text(children, needle, new)
        }
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries
            .iter_mut()
            .any(|entry| edit_text(entry, needle, new)),
        Paragraph::Checklist { items } => items.iter_mut().any(|item| edit_item(item, needle, new)),
        _ if format!("{:?}", paragraph.content()).contains(needle) => {
            *paragraph.content_mut() = vec![Span::new_text(new)];
            true
        }
        _ => false,
    })
}

#[test]
fn editing_inside_a_container_changes_nothing_else() {
    for (needle, before, after) in [
        ("One", "One\n    lazily *wrapped*\n", "New\n"),
        ("More of two", "More of two", "New"),
        ("Nested, too", "+ Nested, too", "+ New"),
        ("Deeper", "Deeper", "New"),
        ("Quoted", "Quoted\nlazily\n", "New\n"),
        ("Inside b", "Inside b", "New"),
        ("Twice", "Twice", "New"),
        ("Second", "Second", "New"),
        ("Done", "Done", "New"),
        ("Open", "Open", "New"),
        ("Other", "Other *child*", "New"),
    ] {
        let output = edit(NESTED, |paragraphs| {
            assert!(edit_text(paragraphs, needle, "New"), "{needle}");
        });
        assert_eq!(output, NESTED.replace(before, after), "{needle}");
    }
}

fn entries(paragraph: &mut Paragraph) -> &mut Vec<Vec<Paragraph>> {
    paragraph.entries_mut()
}

#[test]
fn new_items_look_like_their_siblings() {
    let output = edit("*   a\n*   b\n", |paragraphs| {
        entries(&mut paragraphs[0]).insert(1, vec![text("New")]);
    });
    assert_eq!(output, "*   a\n*   New\n*   b\n");

    let output = edit("> - a\n>\n> - b\n", |paragraphs| {
        let list = &mut paragraphs[0].children_mut()[0];
        entries(list).push(vec![text("New")]);
    });
    assert_eq!(output, "> - a\n>\n> - b\n>\n> - New\n");

    let output = edit("- a\n- b\n", |paragraphs| {
        entries(&mut paragraphs[0])[0]
            .push(Paragraph::new_unordered_list().with_entries(vec![vec![text("New")]]));
    });
    assert_eq!(output, "- a\n  - New\n- b\n");
}

#[test]
fn indented_code_in_an_item_is_replaced_along_with_its_indentation() {
    let output = edit(NESTED, |paragraphs| {
        assert!(edit_text(paragraphs, "indented", "New\n"));
    });
    let expected = NESTED.replace("        indented\n", "    ```\n    New\n    ```\n");
    assert_eq!(output, expected);
}

#[test]
fn collapsed_reference_at_the_end_of_an_item_is_replaced_as_a_whole() {
    let source = "- One\n- [ref][]\n\n[ref]: https://example.com\n";
    let output = edit(source, |paragraphs| {
        entries(&mut paragraphs[0])[1] = vec![text("New")];
    });
    assert_eq!(output, source.replace("[ref][]", "New"));
}

#[test]
fn removed_items_leave_no_gap_behind() {
    let remove = |source: &str, index: usize| {
        edit(source, |paragraphs| {
            entries(&mut paragraphs[0]).remove(index);
        })
    };
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 0), "* b\n* c\n\nEnd\n");
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 1), "* a\n* c\n\nEnd\n");
    assert_eq!(remove("* a\n* b\n* c\n\nEnd\n", 2), "* a\n* b\n\nEnd\n");
    assert_eq!(remove("* a\n\n* b\n\n* c\n", 1), "* a\n\n* c\n");
}

#[test]
fn ordered_items_are_renumbered() {
    let source = "8. a\n9. b\n\n   > c\n10. d\n";
    let output = edit(source, |paragraphs| {
        entries(&mut paragraphs[0]).insert(0, vec![text("New")]);
    });
    assert_eq!(output, "8. New\n9. a\n10. b\n\n    > c\n11. d\n");
    let output = edit(&output, |paragraphs| {
        entries(&mut paragraphs[0]).remove(0);
    });
    assert_eq!(output, "8. a\n9.  b\n\n    > c\n10. d\n");

    // Some people let Markdown do the counting.
    let output = edit("1. a\n1. b\n", |paragraphs| {
        entries(&mut paragraphs[0]).push(vec![text("New")]);
    });
    assert_eq!(output, "1. a\n1. b\n1. New\n");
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
        .replace("[X] Done", "[ ] Done")
        .replace("[ ] Child", "[x] Child");
    assert_eq!(output, expected);
}

const ALERTS: &str = "
> [!note]
> *a*
> b
>
> * c
>   > [!Tip]
>   >
>   > __d__

> [!WARNING]
> * > [!NOTE]
>   > # e
>
> f
";

/// Like `random_edits_survive_a_roundtrip`, but at any depth.
#[test]
fn random_edits_inside_containers_survive_a_roundtrip() {
    fn mutate(
        paragraphs: &mut Vec<Paragraph>,
        label: usize,
        random: &mut dyn FnMut(usize) -> usize,
    ) {
        let index = random(paragraphs.len());
        let descend = random(4) > 0;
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
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries }
                if descend && !entries.is_empty() =>
            {
                let entry = random(entries.len());
                match random(6) {
                    0 if entries.len() > 1 => {
                        entries.remove(entry);
                    }
                    1 => entries.insert(entry, vec![text(&format!("Item {label}"))]),
                    2 => entries.push(vec![text(&format!("Item {label}")), text("More")]),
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
                match random(4) {
                    0 => items[item].checked ^= true,
                    1 => items.insert(
                        item,
                        tdoc::ChecklistItem::new(false)
                            .with_content(vec![Span::new_text(format!("Task {label}"))]),
                    ),
                    2 if items.len() > 1 => {
                        items.remove(item);
                    }
                    _ => items[item].content = vec![Span::new_text(format!("Task {label}"))],
                }
                return;
            }
            _ => {}
        }
        match random(5) {
            0 if paragraphs.len() > 1 => {
                paragraphs.remove(index);
            }
            1 => paragraphs.insert(index + 1, text(&format!("Inserted {label}"))),
            2 => {
                let paragraph = paragraphs.remove(index);
                let target = random(paragraphs.len() + 1);
                paragraphs.insert(target, paragraph);
            }
            3 => {
                paragraphs[index] = Paragraph::new_quote().with_children(vec![text("Quote")]);
            }
            _ => paragraphs[index] = text(&format!("Replaced {label}")),
        }
    }

    let mut seed = 1u32;
    let mut random = move |limit: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % limit
    };
    for round in 0..4000 {
        let mut source = NESTED.to_string();
        if round % 4 >= 2 {
            source.push_str(ALERTS);
        }
        if round % 2 == 1 {
            source = source.replace('\n', "\r\n");
        }
        let original = parse(&source);
        let mut document = original.document().clone();
        for step in 0..1 + random(4) {
            mutate(&mut document.paragraphs, step, &mut random);
        }
        let output = splice(&original, &document);
        let reparsed = parse(&output);
        let (read, expected) = (&reparsed.document().paragraphs, &document.paragraphs);
        for (index, (read, expected)) in read.iter().zip(expected).enumerate() {
            assert_eq!(read, expected, "round {round}, index {index}:\n{output}");
        }
        assert_eq!(read.len(), expected.len(), "round {round}:\n{output}");
        assert_eq!(splice(&reparsed, &document), output, "round {round}");
        assert_eq!(output.contains('\r'), round % 2 == 1);
    }
}

#[test]
fn code_blocks_keep_their_fences() {
    let source = "- a\n\n  ~~~~ rust {x=1}\n  fn a() {}\n\n  fn b() {}\n  ~~~~\n\nEnd\n";
    let replace = |code: &str| {
        edit(source, |paragraphs| {
            assert!(edit_text(paragraphs, "fn", code));
        })
    };
    assert_eq!(
        replace("fn a() {}\n\nfn c() {}\n"),
        source.replace("fn b", "fn c")
    );
    assert_eq!(
        replace("```\n"),
        source.replace("fn a() {}\n\n  fn b() {}", "```")
    );
    // The code would end at its second line.
    assert_eq!(
        replace("a\n~~~~~\n"),
        "- a\n\n  ```rust {x=1}\n  a\n  ~~~~~\n  ```\n\nEnd\n"
    );
}

#[test]
fn edited_tables_keep_their_alignment() {
    let source = "*Text*\n\n| a | b | c | d |\n|---|:--|:-:|--:|\n| 1 | 2 | 3 | 4 |\n\n*End*\n";
    let edited = edit(source, |paragraphs| match &mut paragraphs[1] {
        Paragraph::Table { rows } => {
            rows[1].cells[0].content = vec![Span::new_text("long")];
        }
        other => panic!("not a table: {other:?}"),
    });
    assert_eq!(
        edited,
        "*Text*\n\n\
         | a    | b   | c   | d   |\n\
         |------|:----|:---:|----:|\n\
         | long | 2   | 3   | 4   |\n\n\
         *End*\n"
    );
    // Nothing changes when reading it again.
    let (original, reparsed) = (parse(source), parse(&edited));
    let alignments = |parsed: &SourceDocument| match &parsed.document().paragraphs[1] {
        Paragraph::Table { rows } => rows
            .iter()
            .flat_map(|row| &row.cells)
            .map(|cell| cell.alignment)
            .collect::<Vec<_>>(),
        other => panic!("not a table: {other:?}"),
    };
    assert_eq!(alignments(&original), alignments(&reparsed));
}

#[test]
fn tables_without_a_header_keep_their_alignment() {
    let cell = TableCell::new_data()
        .with_alignment(Some(Alignment::Right))
        .with_content(vec![Span::new_text("1")]);
    let table = Paragraph::new_table().with_rows(vec![TableRow::new().with_cells(vec![cell])]);
    let mut output = Vec::new();
    markdown::write(&mut output, &Document::new().with_paragraphs(vec![table])).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output, "|     |\n|----:|\n| 1   |\n");
}
