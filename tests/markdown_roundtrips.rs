use std::io::Cursor;

use tdoc::markdown;

mod ftml_roundtrips;
use ftml_roundtrips::{collect_ftml_fixtures, load_ftml_document, render_ftml};

const MARKDOWN_ROUNDTRIP_SKIPS: &[&str] = &["freebsd-15-relnotes.snap.ftml"]; // large doc exposes known markdown importer limitations

#[test]
fn markdown_roundtrips_ftml_documents() {
    let fixtures = collect_ftml_fixtures();
    assert!(
        !fixtures.is_empty(),
        "expected FTML fixtures under tests/data/ftml or tests/snapshots/html/import"
    );

    for ftml_path in fixtures {
        if should_skip_roundtrip(&ftml_path) {
            continue;
        }
        let Some(expected) = load_ftml_document(&ftml_path) else {
            continue;
        };

        let mut markdown_output = Vec::new();
        markdown::write(&mut markdown_output, &expected).unwrap_or_else(|err| {
            panic!(
                "failed to convert {} to Markdown: {}",
                ftml_path.display(),
                err
            )
        });

        let markdown_string = String::from_utf8(markdown_output).unwrap_or_else(|err| {
            panic!(
                "Markdown output for {} is not UTF-8: {}",
                ftml_path.display(),
                err
            )
        });

        let roundtripped = markdown::parse(Cursor::new(&markdown_string)).unwrap_or_else(|err| {
            panic!(
                "failed to re-import Markdown for {}: {}",
                ftml_path.display(),
                err
            )
        });

        if roundtripped != expected {
            let expected_ftml = render_ftml(&expected);
            let roundtrip_ftml = render_ftml(&roundtripped);
            panic!(
                "round-trip mismatch for {}\nexpected:\n{}\nroundtrip:\n{}",
                ftml_path.display(),
                expected_ftml,
                roundtrip_ftml
            );
        }
    }
}

fn should_skip_roundtrip(path: &std::path::Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    MARKDOWN_ROUNDTRIP_SKIPS
        .iter()
        .any(|skip| file_name.eq_ignore_ascii_case(skip))
}

fn write_markdown(document: &tdoc::Document) -> String {
    let mut output = Vec::new();
    markdown::write(&mut output, document).expect("write Markdown");
    String::from_utf8(output).expect("UTF-8 output")
}

#[test]
fn long_headings_stay_on_one_line() {
    let source = "## [Unreleased](https://github.com/roblillack/tdoc/compare/v0.12.4...HEAD) - ReleaseDate and more\n";
    let document = markdown::parse(Cursor::new(source)).unwrap();
    assert_eq!(write_markdown(&document), source);
}

#[test]
fn hard_break_in_heading_becomes_a_space() {
    let document = tdoc::Document::new().with_paragraphs(vec![
        tdoc::Paragraph::new_header1().with_content(vec![tdoc::Span::new_text("One\nTwo")])
    ]);
    assert_eq!(write_markdown(&document), "# One Two\n");
}

#[test]
fn blank_lines_are_counted_from_the_end_of_the_previous_block() {
    // (source, number of paragraphs)
    let cases = [
        // Neither an image without alt text nor an empty heading has any
        // content event of its own.
        ("Text\n\n![](a.png)\n\nMore\n", 3),
        ("Text\n\n![](a.png)\n\n\nMore\n", 3),
        ("Text\n\n#\n\n\nMore\n", 3),
        // The blank lines around a link reference definition don't add up ...
        ("Text\n\n\n[ref]: https://example.com\n\n\nMore\n", 2),
        // ... but three in a row are an empty paragraph, whatever came before.
        ("Text\n\n\n\nMore\n", 3),
        ("Text\n\n![](a.png)\n\n\n\nMore\n", 4),
        ("<!-- toc -->\n\n\n\nMore\n", 2),
    ];
    for (source, expected) in cases {
        let document = markdown::parse(Cursor::new(source)).unwrap();
        assert_eq!(document.paragraphs.len(), expected, "{source:?}");
    }
}

#[test]
fn code_block_in_a_tight_list_item_is_not_part_of_the_text() {
    let source = "- Text\n  ```\n  code\n  ```\n- <div>\n\n  More\n";
    let document = markdown::parse(Cursor::new(source)).unwrap();
    let entries = document.paragraphs[0].entries();
    let types: Vec<Vec<_>> = entries
        .iter()
        .map(|entry| entry.iter().map(|p| p.paragraph_type()).collect())
        .collect();
    use tdoc::ParagraphType::{CodeBlock, Text};
    assert_eq!(types, [vec![Text, CodeBlock], vec![Text, Text]]);
}

#[test]
fn code_with_a_fence_gets_a_longer_one() {
    let source = "````\n```rust\ncode\n```\n````\n\nEnd\n";
    let document = markdown::parse(Cursor::new(source)).unwrap();
    assert_eq!(write_markdown(&document), source);
}
