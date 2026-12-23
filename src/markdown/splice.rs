//! Writing only those parts of a Markdown file that were edited.

use super::{
    alert_marker, can_follow_alert_marker, collect_plain_text, language_line,
    needs_block_separator, write_checklist_items, write_paragraph, write_paragraphs,
    FOOTNOTE_INDENTATION,
};
use crate::source::{
    checklist_similarity, entry_similarity, is_alike, is_empty, join_items, line_break,
    line_prefix, plan, splice_blocks, with_line_breaks, Container, ContainerKind, Inner, Op,
    SourceBlock, SourceItem, Syntax,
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
                Paragraph::Quote { .. } | Paragraph::Alert { .. },
                Paragraph::Quote { .. } | Paragraph::Alert { .. },
            ) => splice_quote(source, &block.range, blocks, old, new),
            (Inner::Blocks(blocks), Paragraph::Footnote { .. }, Paragraph::Footnote { .. }) => {
                splice_footnote(source, &block.range, blocks, old, new)
            }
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
            (_, Paragraph::CodeBlock { .. }, Paragraph::CodeBlock { content, .. }) => {
                let language =
                    (old.language() != new.language()).then(|| new.language().unwrap_or_default());
                Ok(splice_code_block(source, &block.range, language, content))
            }
            _ => Ok(None),
        }
    }

    fn needs_blank_line(
        &self,
        (previous, _): (&Paragraph, &str),
        (next, next_source): (&Paragraph, &str),
    ) -> bool {
        let ends_itself = matches!(
            previous,
            Paragraph::Header1 { .. }
                | Paragraph::Header2 { .. }
                | Paragraph::Header3 { .. }
                | Paragraph::Header4 { .. }
                | Paragraph::Header5 { .. }
                | Paragraph::Header6 { .. }
                | Paragraph::CodeBlock { .. }
                | Paragraph::HorizontalRule
        );
        // Lists and quotes that would continue one above are told apart by
        // `separator`, or can't have been directly below it to begin with.
        let interrupts_text = [
            "#", "```", "~~~", "***", "___", "- ", "* ", "+ ", "1. ", "1) ", ">",
        ]
        .iter()
        .any(|marker| next_source.starts_with(marker));
        !ends_itself && !interrupts_text && !matches!(next, Paragraph::Footnote { .. })
    }

    fn separator(
        &self,
        (previous, previous_source): (&Paragraph, &str),
        (next, next_source): (&Paragraph, &str),
    ) -> Option<&'static str> {
        // An indented block below a list belongs to the last item. The same goes for
        // footnotes.
        let continues_item = next_source.starts_with([' ', '\t'])
            && (is_list(previous)
                || matches!(
                    previous,
                    Paragraph::DefinitionList { .. } | Paragraph::Footnote { .. }
                ));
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

/// Replaces the content of a fenced code block, but keeps its fences. `language` is
/// only given if it has changed.
fn splice_code_block(
    source: &str,
    range: &Range<usize>,
    language: Option<&str>,
    new: &[Span],
) -> Option<String> {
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
    let mut output = match language {
        Some(language) => {
            let language = language_line(language);
            if fence_char == '`' && language.contains('`') {
                return None;
            }
            format!("{}{language}", &opening[..fence_len(opening)])
        }
        None => opening.to_string(),
    };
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

/// Writes a quote or alert. The first line of an alert is not one of its blocks.
fn splice_quote(
    source: &str,
    range: &Range<usize>,
    blocks: &[SourceBlock],
    old: &Paragraph,
    new: &Paragraph,
) -> io::Result<Option<String>> {
    let (old_children, new_children) = (old.children(), new.children());
    let kind = ContainerKind::Quote;
    if old.alert().is_none() && new.alert().is_none() {
        return splice_container(source, range, blocks, old_children, new_children, kind);
    }

    let is_quote_marker = |ch: char| ch.is_whitespace() || ch == '>';
    let text = &source[range.clone()];
    let start = range.end - text.trim_start_matches(is_quote_marker).len();
    let marker = match old.alert() {
        Some(_) => match source[start..range.end].find(']') {
            Some(end) => start..start + end + 1,
            None => return Ok(None),
        },
        None => start..start,
    };
    let new_marker = match new.alert() {
        Some(_) if old.alert() == new.alert() => source[marker.clone()].to_string(),
        Some(alert) => alert_marker(alert),
        None => String::new(),
    };
    // An editor may need a paragraph for the caret where there is no text.
    let text_of = |children: &[Paragraph]| -> Vec<Paragraph> {
        children.iter().filter(|p| !is_empty(p)).cloned().collect()
    };
    let is_same_text = text_of(old_children) == text_of(new_children);
    if is_same_text && old.alert().is_some() && new.alert().is_some() {
        return Ok(Some(format!(
            "{}{new_marker}{}",
            &source[range.start..marker.start],
            &source[marker.end..range.end]
        )));
    }

    let Some(first) = blocks.first() else {
        return Ok(None);
    };
    let content = first.range.start;
    if old.alert().is_none() && content != start {
        // There's something in front of the text.
        return Ok(None);
    }
    let prefix = line_prefix(source, start);
    let inner = content..range.end;
    let Some(text) = splice_container_with(
        source,
        &inner,
        blocks,
        old_children,
        new_children,
        kind,
        &prefix,
    )?
    else {
        return Ok(None);
    };
    let before = &source[range.start..marker.start];
    if new.alert().is_none() {
        return Ok(Some(format!("{before}{text}")));
    }

    let mut gap = source[marker.end..content].to_string();
    let line_break = line_break(source);
    if old.alert().is_none() {
        gap = format!("{line_break}{prefix}");
    }
    let is_new = old.alert().is_none() || old_children.first() != new_children.first();
    let first = new_children.iter().find(|paragraph| !is_empty(paragraph));
    if gap.matches('\n').count() == 1
        && is_new
        && first.is_some_and(|first| !can_follow_alert_marker(first, &text))
    {
        gap = format!("{line_break}{}{line_break}{prefix}", prefix.trim_end());
    }
    Ok(Some(format!("{before}{new_marker}{gap}{text}")))
}

/// Writes the blocks of a footnote with the same label.
fn splice_footnote(
    source: &str,
    range: &Range<usize>,
    blocks: &[SourceBlock],
    old: &Paragraph,
    new: &Paragraph,
) -> io::Result<Option<String>> {
    let (old_children, new_children) = (old.children(), new.children());
    let is_text = |block: Option<&Paragraph>| matches!(block, Some(Paragraph::Text { .. }));
    // The lines of the first block may have any indentation, which only makes no
    // difference if it is text.
    let keeps_first = old_children.first() == new_children.first()
        || (is_text(old_children.first()) && is_text(new_children.first()));
    if old.footnote_label() != new.footnote_label() || !keeps_first {
        return Ok(None);
    }
    let prefix = format!("{}{FOOTNOTE_INDENTATION}", line_prefix(source, range.start));
    let kind = ContainerKind::Quote;
    splice_container_with(
        source,
        range,
        blocks,
        old_children,
        new_children,
        kind,
        &prefix,
    )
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
    let Some(first) = blocks.first() else {
        return Ok(None);
    };
    let prefix = line_prefix(source, first.range.start);
    splice_container_with(source, range, blocks, old, new, kind, &prefix)
}

/// Like [`splice_container`], but with the text that all lines start with.
fn splice_container_with(
    source: &str,
    range: &Range<usize>,
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
    kind: ContainerKind,
    prefix: &str,
) -> io::Result<Option<String>> {
    // Markdown has no empty paragraphs inside of containers.
    let new: Vec<Paragraph> = new.iter().filter(|p| !is_empty(p)).cloned().collect();
    let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
        return Ok(None);
    };
    if new.is_empty() || last.paragraphs.end != old.len() {
        return Ok(None);
    }
    if kind == ContainerKind::ListItem && !is_alike(&old[0], &new[0]) {
        // Not everything can be on the same line as the marker.
        return Ok(None);
    }
    let content = first.range.start..last.range.end;
    let container = Container {
        source,
        range: content.clone(),
        blocks,
        paragraphs: old,
        prefix: prefix.to_string(),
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
        entry_similarity(self, other)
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
        checklist_similarity(self, other)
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
    let Some(first) = items.first() else {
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
    let ops = plan(&units, old, new, &T::similarity);
    let ranges: Vec<_> = items.iter().map(|item| item.range.clone()).collect();
    let render = |new: &T, count: usize, prefix: &str| -> io::Result<String> {
        let text = new.render(&marker_for(count), prefix)?;
        let text = text.trim_end_matches('\n').to_string();
        Ok(with_line_breaks(text, line_break))
    };
    let mut write = |op: &Op, count: usize| match *op {
        Op::Keep(index) | Op::Move(index) | Op::Delete(index) => {
            let text = source[items[index].range.clone()].to_string();
            Ok(renumber(text, index, count, numbering, &prefix))
        }
        Op::Replace(index, new_index) => {
            let item = &items[index];
            match old[index].splice(source, item, &new[new_index])? {
                Some(text) => Ok(renumber(text, index, count, numbering, &prefix)),
                None => {
                    let prefix = line_prefix(source, item.range.start);
                    render(&new[new_index], count, &prefix)
                }
            }
        }
        Op::Insert(new_index) => render(&new[new_index], count, &prefix),
    };
    join_items(source, range, &ranges, new_gap, ops, &mut write).map(Some)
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
