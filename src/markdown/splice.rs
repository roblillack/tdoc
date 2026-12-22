//! Writing only those parts of a Markdown file that were edited.

use super::{
    collect_plain_text, needs_block_separator, write_checklist_items, write_heading,
    write_paragraph, write_paragraphs,
};
use crate::source::{
    is_empty, line_break, line_prefix, plan, similarity, splice_blocks, text_similarity,
    trim_blank_end, with_line_breaks, Container, ContainerKind, Inner, Op, SourceBlock, SourceItem,
    Syntax,
};
use crate::{ChecklistItem, Paragraph, Span};
use std::io;
use std::ops::Range;

pub(super) struct MarkdownSyntax;

impl Syntax for MarkdownSyntax {
    fn render(&self, paragraph: &Paragraph, prefix: &str) -> io::Result<String> {
        render(paragraph, prefix)
    }

    fn splice_inside(
        &self,
        source: &str,
        block: &SourceBlock,
        old: &Paragraph,
        new: &Paragraph,
    ) -> io::Result<Option<String>> {
        match (&block.inner, old, new) {
            (
                Inner::Blocks(blocks),
                Paragraph::Quote { children: old },
                Paragraph::Quote { children: new },
            ) => splice_container(source, &block.range, blocks, old, new, ContainerKind::Quote),
            (
                Inner::Items(items),
                Paragraph::UnorderedList { entries: old },
                Paragraph::UnorderedList { entries: new },
            )
            | (
                Inner::Items(items),
                Paragraph::OrderedList { entries: old },
                Paragraph::OrderedList { entries: new },
            ) => splice_list(source, &block.range, items, old, new),
            (
                Inner::Items(items),
                Paragraph::Checklist { items: old },
                Paragraph::Checklist { items: new },
            ) => splice_list(source, &block.range, items, old, new),
            (_, Paragraph::CodeBlock { .. }, Paragraph::CodeBlock { content: new }) => {
                Ok(splice_code_block(source, &block.range, new))
            }
            (_, Paragraph::Text { .. }, Paragraph::Text { content }) if !is_empty(new) => {
                splice_deep_heading(source, &block.range, content)
            }
            _ => Ok(None),
        }
    }

    fn needs_blank_line(
        &self,
        (previous, previous_source): (&Paragraph, &str),
        (_, next_source): (&Paragraph, &str),
    ) -> bool {
        let ends_itself = matches!(
            previous,
            Paragraph::Header1 { .. }
                | Paragraph::Header2 { .. }
                | Paragraph::Header3 { .. }
                | Paragraph::CodeBlock { .. }
                | Paragraph::HorizontalRule
        ) || deep_heading_marker(previous_source).is_some();
        // Lists and quotes that would continue one above are told apart by
        // `separator`, or can't have been directly below it to begin with.
        let interrupts_text = [
            "#", "```", "~~~", "***", "___", "- ", "* ", "+ ", "1. ", "1) ", ">",
        ]
        .iter()
        .any(|marker| next_source.starts_with(marker));
        !ends_itself && !interrupts_text
    }

    fn separator(
        &self,
        (previous, previous_source): (&Paragraph, &str),
        (next, next_source): (&Paragraph, &str),
    ) -> Option<&'static str> {
        // An indented block below a list belongs to the last item.
        let continues_item = next_source.starts_with([' ', '\t'])
            && (is_list(previous) || matches!(previous, Paragraph::DefinitionList { .. }));
        // Two lists with the same kind of marker are one list.
        let continues_list = is_list(previous)
            && is_list(next)
            && list_marker(previous_source) == list_marker(next_source);
        (continues_item || continues_list || needs_block_separator(previous, next))
            .then_some("<!-- -->")
    }
}

fn is_list(paragraph: &Paragraph) -> bool {
    matches!(
        paragraph,
        Paragraph::OrderedList { .. }
            | Paragraph::UnorderedList { .. }
            | Paragraph::Checklist { .. }
    )
}

/// The character that tells the lists of different kinds apart: `-`, `*` or `+`
/// for bullet lists, and `.` or `)` for ordered ones.
fn list_marker(source: &str) -> Option<char> {
    source.trim_start().chars().find(|ch| !ch.is_ascii_digit())
}

fn render(paragraph: &Paragraph, prefix: &str) -> io::Result<String> {
    let mut output = Vec::new();
    write_paragraph(&mut output, paragraph, prefix, prefix)?;
    without_prefix(output, prefix)
}

/// The writer starts the first line with the prefix, but that's in the source.
fn without_prefix(output: Vec<u8>, prefix: &str) -> io::Result<String> {
    let mut text = String::from_utf8(output).map_err(io::Error::other)?;
    if text.starts_with(prefix) {
        text.drain(..prefix.len());
    }
    Ok(text)
}

/// Replaces the content of a fenced code block, but keeps its fences and with
/// them the name of the language.
fn splice_code_block(source: &str, range: &Range<usize>, new: &[Span]) -> Option<String> {
    let text = &source[range.clone()];
    let fence_char = text.chars().next().filter(|ch| matches!(ch, '`' | '~'))?;
    let fence_len = |line: &str| line.len() - line.trim_start_matches(fence_char).len();
    let opening = text.lines().next()?;
    let closing = &text[text.rfind('\n')? + 1..];
    let closing_fence = closing.trim_start_matches([' ', '\t', '>']).trim_end();
    let is_closed = fence_len(closing_fence) >= fence_len(opening)
        && fence_len(closing_fence) == closing_fence.len();
    let mut code = String::new();
    for span in new {
        collect_plain_text(span, &mut code);
    }
    let ends_early = code
        .lines()
        .any(|line| fence_len(line.trim_start()) >= fence_len(opening));
    if fence_len(opening) < 3 || !is_closed || ends_early {
        return None;
    }

    let line_break = line_break(source);
    let prefix = line_prefix(source, range.start);
    let mut output = opening.to_string();
    for line in code.lines() {
        output.push_str(line_break);
        output.push_str(if line.is_empty() {
            prefix.trim_end()
        } else {
            &prefix
        });
        output.push_str(line);
    }
    output.push_str(line_break);
    output.push_str(closing);
    Some(output)
}

/// The document model has only three levels of headings, the others are read as
/// text. This returns the `#`s of such a heading.
fn deep_heading_marker(source: &str) -> Option<&str> {
    let level = source.len() - source.trim_start_matches('#').len();
    let is_heading = source[level..].starts_with([' ', '\t']);
    ((4..=6).contains(&level) && is_heading).then(|| &source[..level])
}

/// Replaces the text of a heading that has no equivalent in the document model.
fn splice_deep_heading(
    source: &str,
    range: &Range<usize>,
    new: &[Span],
) -> io::Result<Option<String>> {
    let Some(marker) = deep_heading_marker(&source[range.clone()]) else {
        return Ok(None);
    };
    let mut output = Vec::new();
    write_heading(&mut output, "", marker, new)?;
    let text = String::from_utf8(output).map_err(io::Error::other)?;
    Ok(Some(text.trim_end_matches('\n').to_string()))
}

/// Writes the blocks of a quote or list item, along with everything else that is
/// in the given range.
fn splice_container(
    source: &str,
    range: &Range<usize>,
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
    kind: ContainerKind,
) -> io::Result<Option<String>> {
    // Markdown has no empty paragraphs inside of containers.
    let new: Vec<Paragraph> = new.iter().filter(|p| !is_empty(p)).cloned().collect();
    let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
        return Ok(None);
    };
    if new.is_empty() || last.paragraphs.end != old.len() {
        return Ok(None);
    }
    if kind == ContainerKind::ListItem && old[0].paragraph_type() != new[0].paragraph_type() {
        // Not everything can be on the same line as the marker.
        return Ok(None);
    }
    let content = first.range.start..last.range.end;
    let container = Container {
        source,
        range: content.clone(),
        blocks,
        paragraphs: old,
        prefix: line_prefix(source, content.start),
        kind,
    };
    let text = splice_blocks(&container, &new, &MarkdownSyntax)?;
    Ok(Some(format!(
        "{}{text}{}",
        &source[range.start..content.start],
        &source[content.end..range.end]
    )))
}

/// An entry of any kind of list.
trait Entry: PartialEq + Sized {
    fn similarity(&self, other: &Self) -> u32;

    /// Writes the entry with the given marker, which includes the space after it.
    fn render(&self, marker: &str, prefix: &str) -> io::Result<String>;

    /// Writes only what has changed. Returns `None` if that's not possible.
    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>>;
}

impl Entry for Vec<Paragraph> {
    fn similarity(&self, other: &Self) -> u32 {
        let first = match (self.first(), other.first()) {
            (Some(old), Some(new)) => similarity(old, new),
            _ => 0,
        };
        let shared = self.iter().skip(1).filter(|part| other.contains(part));
        1 + first + 100 * shared.count() as u32
    }

    fn render(&self, marker: &str, prefix: &str) -> io::Result<String> {
        let mut output = Vec::new();
        let first = format!("{prefix}{marker}");
        let continuation = format!("{prefix}{}", " ".repeat(marker.len()));
        if self.iter().all(is_empty) {
            return Ok(marker.trim_end().to_string());
        }
        write_paragraphs(&mut output, self, &first, &continuation)?;
        without_prefix(output, prefix)
    }

    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>> {
        let SourceItem { range, blocks, .. } = item;
        splice_container(source, range, blocks, self, new, ContainerKind::ListItem)
    }
}

impl Entry for ChecklistItem {
    fn similarity(&self, other: &Self) -> u32 {
        fn text(spans: &[Span]) -> String {
            spans
                .iter()
                .map(|span| format!("{}{}", span.text, text(&span.children)))
                .collect()
        }
        let children = self.children.iter();
        let shared = children.filter(|child| other.children.contains(child));
        1 + text_similarity(&text(&self.content), &text(&other.content))
            + 100 * shared.count() as u32
    }

    fn render(&self, _marker: &str, prefix: &str) -> io::Result<String> {
        let mut output = Vec::new();
        write_checklist_items(&mut output, std::slice::from_ref(self), prefix, prefix)?;
        without_prefix(output, prefix)
    }

    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>> {
        // The document model merges everything that isn't a task into the text.
        let Some(checkbox) = &item.checkbox else {
            return Ok(None);
        };
        let (text, children) = match item.blocks.as_slice() {
            [text] if self.children.is_empty() => (text, None),
            [text, children] if !self.children.is_empty() => (text, Some(children)),
            _ => return Ok(None),
        };
        let paragraph = |item: &ChecklistItem| Paragraph::Text {
            content: item.content.clone(),
        };
        if text.paragraphs.len() != 1 || is_empty(&paragraph(self)) || is_empty(&paragraph(new)) {
            return Ok(None);
        }

        let mut output = source[item.range.start..checkbox.start].to_string();
        output.push_str(match (self.checked == new.checked, new.checked) {
            (true, _) => &source[checkbox.clone()],
            (false, true) => "[x]",
            (false, false) => "[ ]",
        });
        output.push_str(&source[checkbox.end..text.range.start]);
        if self.content == new.content {
            output.push_str(&source[text.range.clone()]);
        } else {
            let text = render(&paragraph(new), &line_prefix(source, text.range.start))?;
            output.push_str(&with_line_breaks(
                text.trim_end_matches('\n').to_string(),
                line_break(source),
            ));
        }

        match children {
            Some(_) if self.children == new.children => {
                output.push_str(&source[text.range.end..item.range.end]);
            }
            Some(children) if !new.children.is_empty() => {
                let Inner::Items(items) = &children.inner else {
                    return Ok(None);
                };
                let Some(list) = splice_list(
                    source,
                    &children.range,
                    items,
                    &self.children,
                    &new.children,
                )?
                else {
                    return Ok(None);
                };
                output.push_str(&source[text.range.end..children.range.start]);
                output.push_str(&list);
                output.push_str(&source[children.range.end..item.range.end]);
            }
            None if new.children.is_empty() => {
                output.push_str(&source[text.range.end..item.range.end]);
            }
            _ => return Ok(None),
        }
        Ok(Some(output))
    }
}

/// The part of an item in front of its content.
fn marker<'a>(source: &'a str, item: &SourceItem) -> &'a str {
    let text = &source[item.range.clone()];
    let end = text.find([' ', '\t', '\r', '\n']).unwrap_or(text.len());
    &text[..end]
}

/// How the items of an ordered list are numbered.
#[derive(Clone, Copy)]
struct Numbering {
    first: u64,
    /// Zero if all of the items have the same number.
    step: u64,
}

impl Numbering {
    fn of(source: &str, items: &[SourceItem]) -> Option<Self> {
        let mut numbers = items.iter().map(|item| number(marker(source, item)));
        let first = numbers.next()??;
        let step = match numbers.next() {
            Some(second) if second? == first => 0,
            _ => 1,
        };
        Some(Self { first, step })
    }

    fn get(self, index: usize) -> u64 {
        self.first + self.step * index as u64
    }
}

fn number(marker: &str) -> Option<u64> {
    marker.strip_suffix(['.', ')'])?.parse().ok()
}

fn splice_list<T: Entry>(
    source: &str,
    range: &Range<usize>,
    items: &[SourceItem],
    old: &[T],
    new: &[T],
) -> io::Result<Option<String>> {
    let (Some(first), Some(last)) = (items.first(), items.last()) else {
        return Ok(None);
    };
    if items.len() != old.len() || new.is_empty() {
        return Ok(None);
    }

    let line_break = line_break(source);
    let prefix = line_prefix(source, first.range.start);
    let numbering = Numbering::of(source, items);
    // New items look like the first one.
    let first_marker = marker(source, first);
    let spaces = source[first.range.start + first_marker.len()..first.range.end]
        .bytes()
        .take_while(|&byte| byte == b' ')
        .count();
    let spaces = " ".repeat(if spaces > 4 { 1 } else { spaces.max(1) });
    let marker_for = |index: usize| match numbering {
        Some(numbering) => {
            let delimiter = &first_marker[first_marker.len() - 1..];
            format!("{}{delimiter}{spaces}", numbering.get(index))
        }
        None => format!("{first_marker}{spaces}"),
    };
    let tight_gap = format!("{line_break}{prefix}");
    let blank_gap = format!("{line_break}{}{line_break}{prefix}", prefix.trim_end());
    let is_loose = items.windows(2).any(|pair| {
        let gap = &source[pair[0].range.end..pair[1].range.start];
        gap.matches('\n').count() > 1
    });
    let new_gap = if is_loose { &blank_gap } else { &tight_gap };

    let units: Vec<_> = (0..items.len()).map(|index| index..index + 1).collect();
    let mut output = source[range.start..first.range.start].to_string();
    let mut position = first.range.start;
    // The source between the last item in the output and the next one.
    let mut gap = String::new();
    let mut deleted = false;
    let mut count = 0;
    for op in plan(&units, old, new, &T::similarity) {
        let mut advance = |item: &SourceItem, deleted: &mut bool| {
            if std::mem::take(deleted) {
                gap.truncate(trim_blank_end(&gap).len());
            }
            gap.push_str(&source[position..item.range.start]);
            position = item.range.end;
        };
        let text = match op {
            Op::Delete(index) => {
                advance(&items[index], &mut deleted);
                deleted = true;
                continue;
            }
            Op::Keep(index) => {
                advance(&items[index], &mut deleted);
                let text = source[items[index].range.clone()].to_string();
                renumber(text, index, count, numbering, &prefix)
            }
            Op::Move(index) => {
                let text = source[items[index].range.clone()].to_string();
                renumber(text, index, count, numbering, &prefix)
            }
            Op::Replace(index, new_index) => {
                let item = &items[index];
                advance(item, &mut deleted);
                match old[index].splice(source, item, &new[new_index])? {
                    Some(text) => renumber(text, index, count, numbering, &prefix),
                    None => {
                        let prefix = line_prefix(source, item.range.start);
                        let text = new[new_index].render(&marker_for(count), &prefix)?;
                        let text = text.trim_end_matches('\n').to_string();
                        with_line_breaks(text, line_break)
                    }
                }
            }
            Op::Insert(new_index) => {
                let text = new[new_index].render(&marker_for(count), &prefix)?;
                let text = text.trim_end_matches('\n').to_string();
                with_line_breaks(text, line_break)
            }
        };
        if matches!(op, Op::Insert(_) | Op::Move(_)) {
            // The gap in the source is still to come.
            gap.truncate(trim_blank_end(&gap).len());
            deleted = false;
            if count > 0 {
                gap.push_str(new_gap);
            }
        } else if count == 0 {
            if trim_blank_end(&gap).is_empty() {
                gap.clear();
            }
        } else if !gap.contains('\n') {
            gap = new_gap.clone();
        }
        output.push_str(&gap);
        output.push_str(&text);
        gap.clear();
        count += 1;
    }
    output.push_str(trim_blank_end(&gap));
    output.push_str(&source[last.range.end..range.end]);
    Ok(Some(output))
}

/// Gives an item that was copied from the source the number it has now. Nothing
/// happens if the source didn't count properly to begin with.
fn renumber(
    text: String,
    old_index: usize,
    new_index: usize,
    numbering: Option<Numbering>,
    prefix: &str,
) -> String {
    let Some(numbering) = numbering else {
        return text;
    };
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let old = numbering.get(old_index).to_string();
    let new = numbering.get(new_index).to_string();
    if text[..digits] != old || old == new {
        return text;
    }
    if new.len() < old.len() {
        // More space behind the marker keeps the content where it is.
        let padding = " ".repeat(old.len() - new.len());
        let (delimiter, content) = text[digits..].split_at(1);
        return format!("{new}{delimiter}{padding}{content}");
    }
    // The content moves to the right, so do all of the other lines.
    let padding = " ".repeat(new.len() - old.len());
    let mut output = new;
    for (index, line) in text[digits..].split_inclusive('\n').enumerate() {
        match line.strip_prefix(prefix) {
            Some(rest) if index > 0 && !rest.trim().is_empty() => {
                output.push_str(prefix);
                output.push_str(&padding);
                output.push_str(rest);
            }
            _ => output.push_str(line),
        }
    }
    output
}
