//! Quotes that were split, for example to answer in between.
//!
//! Each part gets the source of what it consists of, inside of the same elements as before.

use super::gockl::{Token, Tokenizer};
use super::splice::splice_blocks;
use super::{
    is_block_level, is_line_break_element, lowercase_name, normalize_void_element,
    paragraph_has_meaningful_content,
};
use crate::source::{diff, line_break, plain_text, Inner, SourceBlock};
use crate::Paragraph;
use std::io;
use std::ops::Range;

/// Part of a quote in the source.
#[derive(Debug, Clone)]
pub(super) struct Part {
    /// Index of the block with the quote.
    pub block: usize,
    /// Which of its blocks are in the part. There may be some in between that aren't.
    children: Range<usize>,
}

/// Finds out which quotes in the source the new quotes were taken from.
pub(super) fn find_parts(
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
) -> Vec<Option<Part>> {
    let quotes: Vec<_> = blocks
        .iter()
        .enumerate()
        .filter_map(
            |(idx, block)| match (&block.inner, &old[block.paragraphs.clone()]) {
                (Inner::Blocks(inner), [Paragraph::Quote { children }]) if !inner.is_empty() => {
                    Some((idx, inner, children))
                }
                _ => None,
            },
        )
        .collect();
    new.iter()
        .map(|paragraph| {
            let Paragraph::Quote { children: new } = paragraph else {
                return None;
            };
            if quotes.is_empty() || old.contains(paragraph) {
                return None;
            }
            let parts = quotes.iter().filter_map(|(idx, inner, children)| {
                let range = find_children(inner, children, new)?;
                Some(Part {
                    block: *idx,
                    children: range,
                })
            });
            parts.max_by_key(|part| part.children.len())
        })
        .collect()
}

/// The blocks of a quote that `new` consists of.
fn find_children(
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
) -> Option<Range<usize>> {
    let block_of = |idx: usize| {
        blocks
            .iter()
            .position(|block| block.paragraphs.contains(&idx))
    };
    // A paragraph that was split is still there in part, at one end of the quote.
    let is_piece = |old: &Paragraph, new: &Paragraph| {
        if !matches!((old, new), (Paragraph::Text { .. }, Paragraph::Text { .. })) {
            return false;
        }
        let (old, new) = (plain_text(old.content()), plain_text(new.content()));
        let (old, new) = (old.trim(), new.trim());
        !new.is_empty() && (old.starts_with(new) || old.ends_with(new))
    };
    let same: Vec<_> = diff(old, new)
        .into_iter()
        .filter(|(idx, _)| paragraph_has_meaningful_content(&old[*idx]))
        .collect();
    let (Some(first), Some(last)) = (same.first(), same.last()) else {
        let new = new
            .iter()
            .find(|new| paragraph_has_meaningful_content(new))?;
        let block = block_of(old.iter().position(|old| is_piece(old, new))?)?;
        return Some(block..block + 1);
    };
    let (mut start, mut end) = (first.0, last.0);
    if first.1 > 0 && start > 0 && is_piece(&old[start - 1], &new[first.1 - 1]) {
        start -= 1;
    }
    if let (Some(old), Some(new)) = (old.get(end + 1), new.get(last.1 + 1)) {
        end += usize::from(is_piece(old, new));
    }
    Some(block_of(start)?..block_of(end)? + 1)
}

/// Writes a part of a quote.
pub(super) fn write_part(
    source: &str,
    block: &SourceBlock,
    part: &Part,
    old: &Paragraph,
    new: &Paragraph,
) -> io::Result<String> {
    let Inner::Blocks(blocks) = &block.inner else {
        unreachable!("only quotes are split");
    };
    let mut blocks = blocks[part.children.clone()].to_vec();
    let paragraphs =
        blocks[0].paragraphs.start..blocks.last().map_or(0, |block| block.paragraphs.end);
    for block in &mut blocks {
        block.paragraphs.start -= paragraphs.start;
        block.paragraphs.end -= paragraphs.start;
    }
    let range = blocks[0].range.start..blocks.last().map_or(0, |block| block.range.end);
    let text = splice_blocks(
        source,
        range.clone(),
        &blocks,
        &old.children()[paragraphs],
        new.children(),
    )?;

    let space = if source[block.content.clone()].contains('\n') {
        line_break(source)
    } else {
        ""
    };
    let before = open_elements(&source[block.content.start..range.start]);
    let after = open_elements(&source[block.content.start..range.end]);
    let mut output = source[block.range.start..block.content.start].to_string();
    output.push_str(space);
    for text in before
        .styles
        .iter()
        .chain(before.tags.iter().map(|tag| &tag.1))
    {
        output.push_str(text);
        output.push_str(space);
    }
    output.push_str(&text);
    for (name, _) in after.tags.iter().rev() {
        output.push_str(&format!("</{name}>"));
    }
    output.push_str(space);
    match &source[block.content.end..block.range.end] {
        "" => output.push_str("</blockquote>"),
        end => output.push_str(end),
    }
    Ok(output)
}

#[derive(Default)]
struct OpenElements {
    /// Name and tag of all elements that have not been closed.
    tags: Vec<(String, String)>,
    /// The style sheets, which are for everything that follows.
    styles: Vec<String>,
}

fn open_elements(source: &str) -> OpenElements {
    let mut open = OpenElements::default();
    let mut offset = 0;
    let mut tokenizer = Tokenizer::new(source);
    loop {
        let start = offset + tokenizer.position();
        let Ok(token) = tokenizer.next_token().map(normalize_void_element) else {
            return open;
        };
        match token {
            Token::StartElement(element) => {
                let name = lowercase_name(element.name());
                if matches!(name.as_str(), "style" | "script") {
                    // There are no tags in there.
                    let rest = source[start..].to_ascii_lowercase();
                    let Some(end) = rest.find(&format!("</{name}")) else {
                        return open;
                    };
                    let end = end + rest[end..].find('>').map_or(rest.len() - end, |at| at + 1);
                    if name == "style" {
                        open.styles.push(source[start..start + end].to_string());
                    }
                    offset = start + end;
                    tokenizer = Tokenizer::new(&source[offset..]);
                    continue;
                }
                if is_line_break_element(&name) || name == "hr" {
                    continue;
                }
                // These don't need an end tag.
                while let Some((last, _)) = open.tags.last() {
                    let is_closed = match last.as_str() {
                        "p" => is_block_level(&name),
                        "li" => name == "li",
                        "dt" | "dd" => matches!(name.as_str(), "dt" | "dd"),
                        "td" | "th" => matches!(name.as_str(), "td" | "th" | "tr" | "tbody"),
                        "tr" => matches!(name.as_str(), "tr" | "tbody" | "tfoot"),
                        _ => false,
                    };
                    if !is_closed {
                        break;
                    }
                    open.tags.pop();
                }
                open.tags.push((name, element.raw().to_string()));
            }
            Token::EndElement(element) => {
                let name = lowercase_name(element.name());
                if let Some(idx) = open.tags.iter().rposition(|(other, _)| *other == name) {
                    open.tags.truncate(idx);
                }
            }
            _ => {}
        }
    }
}
