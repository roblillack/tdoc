//! Finding the source of what the parser returns.

use crate::metadata::Metadata;
use asciidoc_parser::Span;
use once_cell::sync::Lazy;
use regex::Regex;
use std::ops::Range;

/// Maps places in the text that has been parsed to those in the source.
///
/// Before parsing, line breaks are normalized and conditional directives are
/// evaluated, so lines can be missing, and some of them are different.
pub(super) struct Lines<'a> {
    pub source: &'a str,
    /// The text that has been parsed.
    text: &'a str,
    lines: Vec<Line>,
    /// What is set in the header of the document.
    pub metadata: Metadata,
}

struct Line {
    /// Where the line is in the parsed text.
    start: usize,
    len: usize,
    /// Where the line is in the source, without the line break.
    source: Range<usize>,
    /// Whether the text of the line is the same in both places.
    is_verbatim: bool,
}

impl<'a> Lines<'a> {
    pub fn new(
        source: &'a str,
        document: &'a asciidoc_parser::Document,
        metadata: Metadata,
    ) -> Self {
        let mut source_lines = Vec::new();
        // The byte order mark is not a part of the first line.
        let content = source.trim_start_matches('\u{feff}');
        let mut start = source.len() - content.len();
        for line in content.split_inclusive('\n') {
            source_lines.push(start..start + without_line_break(line).len());
            start += line.len();
        }
        source_lines.push(source.len()..source.len());

        let text = document.span().data();
        let mut lines = Vec::new();
        let mut start = 0;
        for (idx, line) in text.split('\n').enumerate() {
            let number = document.source_map().origin_at(idx + 1, 1).line;
            let range = source_lines
                .get(number.saturating_sub(1))
                .cloned()
                .unwrap_or(source.len()..source.len());
            lines.push(Line {
                start,
                len: line.len(),
                is_verbatim: source[range.clone()].starts_with(line),
                source: range,
            });
            start += line.len() + 1;
        }
        Self {
            source,
            text,
            lines,
            metadata,
        }
    }

    /// Where a part of the document is in the source, without any whitespace at
    /// its end. Returns `None` if it isn't there.
    pub fn range(&self, span: Span<'_>) -> Option<Range<usize>> {
        // Some of the blocks have a source of their own.
        let data = span.data().trim_end();
        let start = (data.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        let end = start + data.len();
        if self.text.get(start..end)? != data {
            return None;
        }
        let range = self.position(start)?..self.position(end)?;
        (range.start <= range.end).then_some(range)
    }

    /// Like [`range`](Self::range), but without the comments in front of a block.
    pub fn block_range(&self, span: Span<'_>) -> Option<Range<usize>> {
        let mut range = self.range(span)?;
        while range.start < range.end {
            let line = &self.source[range.start..range.end];
            let line = line.split_inclusive('\n').next().unwrap_or(line);
            if !line.ends_with('\n') || !(line.trim().is_empty() || is_comment(line)) {
                break;
            }
            range.start += line.len();
        }
        Some(range)
    }

    /// Like [`block_range`](Self::block_range), but for text, which can also have
    /// comments at its end, and which starts behind its indentation.
    pub fn text_range(&self, span: Span<'_>) -> Option<Range<usize>> {
        let mut range = self.block_range(span)?;
        while let Some(line_break) = self.source[range.clone()].rfind('\n') {
            let start = range.start + line_break;
            if !is_comment(&self.source[start + 1..range.end]) {
                break;
            }
            let text = &self.source[range.start..start];
            range.end = range.start + text.trim_end().len();
        }
        let text = &self.source[range.clone()];
        range.start += text.len() - text.trim_start_matches([' ', '\t']).len();
        Some(range)
    }

    fn position(&self, offset: usize) -> Option<usize> {
        let idx = self.lines.partition_point(|line| line.start <= offset);
        let line = &self.lines[idx.checked_sub(1)?];
        let column = offset - line.start;
        if line.is_verbatim {
            Some(line.source.start + column)
        } else if column == 0 {
            Some(line.source.start)
        } else {
            (column == line.len).then_some(line.source.end)
        }
    }

    /// The line at a position in the source, without the line break.
    pub fn line_around(&self, position: usize) -> Range<usize> {
        line_around(self.source, position)
    }
}

pub(super) fn line_around(source: &str, position: usize) -> Range<usize> {
    let start = source[..position].rfind('\n').map_or(0, |at| at + 1);
    let end = source[start..]
        .find('\n')
        .map_or(source.len(), |at| start + at);
    start..start + without_line_break(&source[start..end]).len()
}

fn without_line_break(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

pub(super) fn is_comment(line: &str) -> bool {
    line.starts_with("//") && !line.starts_with("///")
}

/// Whether the preprocessor does something about a line.
pub(super) fn is_directive(line: &str) -> bool {
    static DIRECTIVE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"^(?:include|ifdef|ifndef|ifeval|endif)::.*\[.*\]\s*$").unwrap());
    DIRECTIVE.is_match(line)
}

/// How many conditional directives a line opens (or closes, if negative).
pub(super) fn condition_depth(line: &str) -> i32 {
    if !is_directive(line) {
        0
    } else if line.starts_with("endif::") {
        -1
    } else if line.starts_with("ifeval::") || (line.starts_with("if") && line.contains("[]")) {
        1
    } else {
        0
    }
}

/// The start of the line after the header. Directives that end what was started in
/// the header are a part of it.
pub(super) fn end_of_header(source: &str, end: usize, first_block: usize) -> usize {
    if end == 0 {
        return 0;
    }
    let next_line = |position: usize| {
        source[position..]
            .find('\n')
            .map_or(source.len(), |at| position + at + 1)
    };
    let end = next_line(end);
    let mut depth: i32 = source[..end].lines().map(condition_depth).sum();
    let mut position = end;
    while depth > 0 && position < source.len() {
        let next = next_line(position);
        depth += condition_depth(&source[position..next]);
        position = next;
    }
    if depth == 0 && position <= first_block {
        position
    } else {
        end
    }
}
