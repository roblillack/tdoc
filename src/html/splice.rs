//! Writing only those parts of an HTML file that were edited.
//!
//! What is between two blocks may be more than whitespace, for example the tags of
//! an element that is not part of the document. That is why a block is always
//! replaced where it is, and new ones are put directly behind the previous one.

use super::gockl::Tokenizer;
use super::split::{find_parts, write_part};
use super::{
    inside_unknown_elements, is_block_level, is_empty_list, list_entry_has_meaningful_content,
    lowercase_name, paragraph_has_meaningful_content,
};
use crate::footnotes::visit_spans_mut;
use crate::ftml::writer::{alert_class, language_class, ALERT_CLASS};
use crate::ftml::Writer;
use crate::source::{
    is_alike, line_break, plan, similarity, text_similarity, Inner, Op, SourceBlock,
    SourceDocument, SourceItem,
};
use crate::{AlertKind, ChecklistItem, Document, InlineStyle, Paragraph, RawSource, Span};
use std::io;
use std::ops::Range;

/// Writes `current`, copying everything that is unchanged from the source.
pub(super) fn splice(original: &SourceDocument, current: &[Paragraph]) -> io::Result<String> {
    let source = original.source();
    let old = &original.document().paragraphs;
    if !original.blocks().is_empty() {
        return splice_blocks(source, 0..source.len(), original.blocks(), old, current);
    }

    // There is no paragraph to go by, but there may still be a page around it.
    let lowercase = source.to_ascii_lowercase();
    let end = ["</body", "</html"]
        .iter()
        .find_map(|tag| lowercase.rfind(tag))
        .unwrap_or(source.len());
    let mut output = source[..end].to_string();
    for paragraph in current.iter().filter(|paragraph| is_kept(paragraph)) {
        output.push_str(&render(paragraph, "", MAX_WIDTH, source)?);
        output.push_str(line_break(source));
    }
    output.push_str(&source[end..]);
    Ok(output)
}

/// Where lines are wrapped, unless the source has only long lines.
const MAX_WIDTH: usize = 80;

/// Paragraphs without any content are left out when reading HTML. Writing them
/// would add more of them with every save.
fn is_kept(paragraph: &Paragraph) -> bool {
    !is_empty_list(paragraph) && paragraph_has_meaningful_content(paragraph)
}

/// One of the things to write into a container.
enum Part {
    /// A part of the source, as it is.
    Copy(usize),
    /// The new version of a part of the source.
    Edit(usize, usize),
    /// Something new.
    New(usize),
}

/// The text of a [`Part`].
struct Output {
    text: String,
    /// Whether it is text without a tag at its start.
    is_bare: bool,
    /// Whether it lacks the tag that would end it.
    is_open: bool,
}

/// Puts the parts of a container together. `ranges` are those in the source.
fn assemble(
    source: &str,
    range: Range<usize>,
    ranges: &[Range<usize>],
    ops: Vec<Op>,
    write: &mut dyn FnMut(Part, &str) -> io::Result<Output>,
) -> io::Result<String> {
    let is_blank = |range: Range<usize>| source[range].trim().is_empty();
    // New parts are set apart in the same way as the existing ones.
    let space = ranges
        .windows(2)
        .map(|pair| pair[0].end..pair[1].start)
        .find(|gap| is_blank(gap.clone()))
        .map(|gap| source[gap].to_string());
    let space_near = |idx: usize| match &space {
        Some(space) => space.clone(),
        None if source.contains('\n') => {
            format!(
                "{}{}",
                line_break(source),
                indentation(source, ranges[idx].start)
            )
        }
        None => String::new(),
    };

    let mut output = String::new();
    let mut position = range.start;
    // The last part that is in the output, and the last one that wasn't deleted.
    let mut previous = None;
    // Whether what was in front of a deleted part is in the output already.
    let mut has_gap = false;
    let mut open_since = None;
    let mut append = |output: &mut String, part: Output| {
        let is_separate = open_since.is_none_or(|start: usize| has_block_tag(&output[start..]));
        if part.is_bare && !is_separate {
            output.push_str("<p>");
            output.push_str(&part.text);
            output.push_str("</p>");
            open_since = None;
            return;
        }
        output.push_str(&part.text);
        open_since = part.is_open.then_some(output.len());
    };

    for op in ops {
        let (part, idx) = match op {
            Op::Keep(idx) => (Part::Copy(idx), idx),
            Op::Replace(idx, new) => (Part::Edit(idx, new), idx),
            Op::Delete(idx) => {
                let gap = position..ranges[idx].start;
                if !is_blank(gap.clone()) {
                    output.push_str(&source[gap]);
                    has_gap = true;
                }
                position = ranges[idx].end;
                continue;
            }
            Op::Insert(_) | Op::Move(_) => {
                let part = match op {
                    Op::Insert(new) => Part::New(new),
                    Op::Move(idx) => Part::Copy(idx),
                    _ => unreachable!("handled above"),
                };
                let near = previous.unwrap_or_else(|| {
                    let next = ranges.iter().position(|range| range.start >= position);
                    next.unwrap_or(ranges.len() - 1)
                });
                let part = write(part, indentation(source, ranges[near].start))?;
                if previous.is_some() {
                    output.push_str(&space_near(near));
                    append(&mut output, part);
                } else {
                    // Go where the first part is.
                    let start = ranges[near].start.max(position);
                    if !(has_gap && is_blank(position..start)) {
                        output.push_str(&source[position..start]);
                    }
                    has_gap = false;
                    position = start;
                    append(&mut output, part);
                    if position < range.end && ranges[near].start == position {
                        output.push_str(&space_near(near));
                    }
                }
                continue;
            }
        };
        if !(has_gap && is_blank(position..ranges[idx].start)) {
            output.push_str(&source[position..ranges[idx].start]);
        }
        has_gap = false;
        let part = write(part, indentation(source, ranges[idx].start))?;
        append(&mut output, part);
        position = ranges[idx].end;
        previous = Some(idx);
    }
    output.push_str(&source[position..range.end]);
    Ok(output)
}

/// Whether there is a tag that sets two blocks apart.
fn has_block_tag(text: &str) -> bool {
    let mut tokenizer = Tokenizer::new(text);
    std::iter::from_fn(|| tokenizer.next_token().ok()).any(|token| {
        token
            .as_element()
            .is_some_and(|element| is_block_level(&lowercase_name(element.name())))
    })
}

/// The whitespace at the start of the line that `position` is in.
fn indentation(source: &str, position: usize) -> &str {
    let line = &source[source[..position].rfind('\n').map_or(0, |at| at + 1)..position];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

pub(super) fn splice_blocks(
    source: &str,
    range: Range<usize>,
    blocks: &[SourceBlock],
    old: &[Paragraph],
    new: &[Paragraph],
) -> io::Result<String> {
    // What was in the source has to stay, even if it doesn't seem to have any content.
    let new: Vec<Paragraph> = new
        .iter()
        .filter(|paragraph| is_kept(paragraph) || old.contains(paragraph))
        .cloned()
        .collect();
    let units: Vec<_> = blocks.iter().map(|b| b.paragraphs.clone()).collect();
    let ranges: Vec<_> = blocks.iter().map(|b| b.range.clone()).collect();
    let ops = plan(&units, old, &new, &similarity);
    let parts = find_parts(blocks, old, &new);
    assemble(source, range, &ranges, ops, &mut |part, indent| {
        if let Part::New(new_idx) | Part::Edit(_, new_idx) = part {
            let is_part = |quote: &super::split::Part| match part {
                // Unless there is another part of it, the quote was merely edited.
                Part::Edit(idx, _) if idx == quote.block => {
                    let parts = parts.iter().flatten();
                    parts.filter(|other| other.block == quote.block).count() > 1
                }
                _ => true,
            };
            if let Some(quote) = parts[new_idx].as_ref().filter(|quote| is_part(quote)) {
                let block = &blocks[quote.block];
                let old = &old[block.paragraphs.start];
                return Ok(Output {
                    text: write_part(source, block, quote, old, &new[new_idx])?,
                    is_bare: false,
                    is_open: false,
                });
            }
        }
        let (idx, text) = match part {
            Part::New(new_idx) => {
                return Ok(Output {
                    text: render(&new[new_idx], indent, MAX_WIDTH, source)?,
                    is_bare: false,
                    is_open: false,
                })
            }
            Part::Copy(idx) => (idx, source[blocks[idx].range.clone()].to_string()),
            Part::Edit(idx, new_idx) => {
                let (block, new) = (&blocks[idx], &new[new_idx]);
                let old = &old[block.paragraphs.clone()];
                match old {
                    [old] if is_alike(old, new) && !old.is_locked() && !new.is_locked() => {
                        (idx, splice_block(source, block, old, new, indent)?)
                    }
                    _ => {
                        return Ok(Output {
                            text: render(new, indent, MAX_WIDTH, source)?,
                            is_bare: false,
                            is_open: false,
                        })
                    }
                }
            }
        };
        let block = &blocks[idx];
        let old = &old[block.paragraphs.start];
        let is_text = matches!(old, Paragraph::Text { .. });
        let is_leaf = old.is_leaf() && !matches!(old, Paragraph::HorizontalRule);
        Ok(Output {
            text,
            is_bare: is_text && block.range == block.content,
            is_open: is_leaf && block.range.end == block.content.end,
        })
    })
}

/// Writes an edited version of a block, but keeps its tags.
fn splice_block(
    source: &str,
    block: &SourceBlock,
    old: &Paragraph,
    new: &Paragraph,
    indent: &str,
) -> io::Result<String> {
    if old.is_leaf()
        && old.paragraph_type() == new.paragraph_type()
        && old.language() == new.language()
        && runs(old.content()) == runs(new.content())
    {
        return Ok(source[block.range.clone()].to_string());
    }
    let content = block.content.clone();
    let has_no_blocks = !matches!(&block.inner, Inner::Blocks(blocks) if !blocks.is_empty());
    let has_label = old.alert().is_some() || old.footnote_label().is_some();
    if old.alert() != new.alert()
        || old.footnote_label() != new.footnote_label()
        || (has_label && has_no_blocks)
    {
        // The type of an alert is in its tag and in its title. The same goes for the
        // label of a footnote.
        return render(new, indent, MAX_WIDTH, source);
    }
    let text = match (&block.inner, old, new) {
        (
            Inner::Blocks(blocks),
            Paragraph::Quote { children: old } | Paragraph::Alert { children: old, .. },
            Paragraph::Quote { children: new } | Paragraph::Alert { children: new, .. },
        )
        | (
            Inner::Blocks(blocks),
            Paragraph::Footnote { children: old, .. },
            Paragraph::Footnote { children: new, .. },
        ) if !blocks.is_empty() => splice_blocks(source, content.clone(), blocks, old, new)?,
        (
            Inner::Items(items),
            Paragraph::UnorderedList { entries: old },
            Paragraph::UnorderedList { entries: new },
        )
        | (
            Inner::Items(items),
            Paragraph::OrderedList { entries: old },
            Paragraph::OrderedList { entries: new },
        ) if !items.is_empty() => splice_items(source, content.clone(), items, old, new)?,
        (
            Inner::Items(items),
            Paragraph::Checklist { items: old },
            Paragraph::Checklist { items: new },
        ) if !items.is_empty() => splice_items(source, content.clone(), items, old, new)?,
        (_, Paragraph::CodeBlock { .. }, _) => {
            // Often, there is another element inside, which tells the language.
            let old_language = old.language().map(language_class);
            let new_language = new.language().map(language_class);
            let has_changed = old_language != new_language;
            let plain = new.clone().with_language(None);
            let rendered = render(&plain, "", MAX_WIDTH, source)?;
            let code = inner_text(&rendered);
            let inside = &source[content.clone()];
            let opening = inside.find('>').map_or("", |at| &inside[..=at]);
            let has_code = opening.starts_with("<code") && inside.trim_end().ends_with("</code>");
            if has_code || (has_changed && old_language.is_none()) {
                // The line break after `<pre>` is not a part of the text there.
                let code = code.strip_prefix(line_break(source)).unwrap_or(code);
                let code = code.strip_suffix(line_break(source)).unwrap_or(code);
                let old_code = match has_code {
                    true => &inside[opening.len()..inside.trim_end().len() - "</code>".len()],
                    false => inside,
                };
                // The last line break is not a part of the text, either.
                let end = if old_code.ends_with('\n') || code.ends_with('\n') {
                    line_break(source)
                } else {
                    ""
                };
                let opening = if has_code { opening } else { "<code>" };
                let opening = match (&old_language, &new_language) {
                    (None, Some(class)) => add_class(opening, class),
                    (Some(old), _) if has_changed => {
                        replace_class(opening, old, new_language.as_deref())
                    }
                    _ => opening.to_string(),
                };
                format!("{opening}{code}{end}</code>")
            } else if old.content() == new.content() {
                inside.to_string()
            } else {
                code.to_string()
            }
        }
        (_, _, _) if old.is_leaf() => rewrap(source, content.clone(), new, indent)?,
        _ => {
            let rendered = render(new, indent, MAX_WIDTH, source)?;
            inner_text(&rendered).to_string()
        }
    };
    let mut start = source[block.range.start..content.start].to_string();
    if let (Some(old), new) = (old.language(), new.language()) {
        if Some(old) != new {
            let new = new.map(language_class);
            start = replace_class(&start, &language_class(old), new.as_deref());
        }
    }
    Ok(format!(
        "{start}{text}{}",
        &source[content.end..block.range.end]
    ))
}

/// A piece of text, along with everything that is applied to it.
#[derive(PartialEq)]
struct Run<'a> {
    text: String,
    styles: Vec<InlineStyle>,
    link_target: Option<&'a str>,
    raw: Option<&'a RawSource>,
}

/// The text without the structure of its spans. Editors may nest them in another way, even
/// if nothing was edited.
fn runs(spans: &[Span]) -> Vec<Run<'_>> {
    fn collect<'a>(
        spans: &'a [Span],
        styles: &[InlineStyle],
        link_target: Option<&'a str>,
        runs: &mut Vec<Run<'a>>,
    ) {
        for span in spans {
            let mut styles = styles.to_vec();
            if span.style != InlineStyle::None && !styles.contains(&span.style) {
                styles.push(span.style);
                styles.sort_by_key(|style| *style as u8);
            }
            let link_target = span.link_target.as_deref().or(link_target);
            let raw = span.raw.as_deref();
            // A link without any text shows its target.
            let is_empty = span.text.is_empty() && raw.is_none();
            if !is_empty || (span.children.is_empty() && span.link_target.is_some()) {
                match runs.last_mut() {
                    Some(last)
                        if raw.is_none()
                            && last.raw.is_none()
                            && last.styles == styles
                            && last.link_target == link_target =>
                    {
                        last.text.push_str(&span.text);
                    }
                    _ => runs.push(Run {
                        text: span.text.clone(),
                        styles: styles.clone(),
                        link_target,
                        raw,
                    }),
                }
            }
            collect(&span.children, &styles, link_target, runs);
        }
    }

    let mut runs = Vec::new();
    collect(spans, &[], None, &mut runs);
    runs
}

/// Writes the text of a paragraph in place of another one.
fn rewrap(source: &str, range: Range<usize>, new: &Paragraph, indent: &str) -> io::Result<String> {
    let text = inside_unknown_elements(source, range.clone());
    let start = &source[range.start..text.start];
    let end = &source[text.end..range.end];
    // Don't start to wrap lines if nobody did so before.
    let width = if source[text].contains('\n') {
        MAX_WIDTH
    } else {
        usize::MAX
    };
    let rendered = render(new, indent, width, source)?;
    Ok(format!("{start}{}{end}", inner_text(&rendered).trim()))
}

/// Adds a class to the tag at the start of some source.
fn add_class(tag: &str, class: &str) -> String {
    if let Some(at) = tag.find("class=\"") {
        let at = at + "class=\"".len();
        return format!("{}{class} {}", &tag[..at], &tag[at..]);
    }
    let end = tag.find('>').unwrap_or(tag.len());
    format!("{} class=\"{class}\"{}", &tag[..end], &tag[end..])
}

/// Replaces a class of a tag, if it has it, or removes it.
fn replace_class(tag: &str, old: &str, new: Option<&str>) -> String {
    let Some(at) = tag.find(old) else {
        return tag.to_string();
    };
    let (start, end) = (&tag[..at], &tag[at + old.len()..]);
    match new {
        Some(new) => format!("{start}{new}{end}"),
        None => format!("{start}{}", end.trim_start_matches(' '))
            .replace(" class=\"\"", "")
            .replace(" \">", "\">"),
    }
}

/// What is between the first and the last tag.
fn inner_text(rendered: &str) -> &str {
    let start = rendered.find('>').map_or(0, |at| at + 1);
    let end = rendered.rfind("</").unwrap_or(rendered.len());
    &rendered[start.min(end)..end]
}

/// Writes a paragraph. All lines but the first start with `indent`. `source` is the file
/// that it is for.
fn render(paragraph: &Paragraph, indent: &str, width: usize, source: &str) -> io::Result<String> {
    let mut document = Document::new().with_paragraphs(vec![paragraph.clone()]);
    visit_spans_mut(&mut document.paragraphs, &mut |span| {
        if let Some(raw) = &mut span.raw {
            raw.text = raw.text.replace('\n', PROTECTED_LINE_BREAK);
        }
    });
    let write = |inline_styles| {
        Writer::new_html()
            .with_max_width(width.saturating_sub(indent.len()))
            .with_inline_styles(inline_styles)
            .write_to_string(&document)
    };
    let mut text = write(true)?;
    if text.contains(ALERT_CLASS) && has_alert_rules(source, &text) {
        text = write(false)?;
    }
    let line_break = line_break(source);
    let mut output = String::new();
    let mut is_code = false;
    for (idx, line) in text.trim_end().split('\n').enumerate() {
        if idx > 0 {
            output.push_str(line_break);
            if !is_code && !line.is_empty() {
                output.push_str(indent);
            }
        }
        output.push_str(line);
        // The writer puts both tags on lines of their own.
        is_code = (is_code || line.trim_start().starts_with("<pre>")) && !line.contains("</pre>");
    }
    Ok(output.replace(PROTECTED_LINE_BREAK, "\n"))
}

/// Whether the stylesheet of the page has rules for all alerts in `text`.
fn has_alert_rules(source: &str, text: &str) -> bool {
    let has_rule = |class: &str| source.contains(&format!(".{class}"));
    has_rule(ALERT_CLASS)
        && AlertKind::ALL.iter().map(alert_class).all(|class| {
            !text.contains(&format!("class=\"{ALERT_CLASS} {class}\"")) || has_rule(&class)
        })
}

/// Stands in for a line break in raw source, which must not be indented. This is from
/// a private use area of Unicode.
const PROTECTED_LINE_BREAK: &str = "\u{10FF0A}";

/// An entry of any kind of list.
trait Entry: PartialEq + Clone {
    fn is_kept(&self) -> bool;

    fn similarity(&self, other: &Self) -> u32;

    /// The list that consists of nothing but this entry.
    fn into_list(self) -> Paragraph;

    /// Writes only what has changed. Returns `None` if that's not possible.
    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>>;

    /// The text of the entry, if it consists of nothing else.
    fn as_text(&self) -> Option<&Paragraph>;
}

impl Entry for Vec<Paragraph> {
    fn is_kept(&self) -> bool {
        list_entry_has_meaningful_content(self)
    }

    fn similarity(&self, other: &Self) -> u32 {
        let first = match (self.first(), other.first()) {
            (Some(old), Some(new)) => similarity(old, new),
            _ => 0,
        };
        let shared = self.iter().skip(1).filter(|part| other.contains(part));
        1 + first + 100 * shared.count() as u32
    }

    fn into_list(self) -> Paragraph {
        Paragraph::new_unordered_list().with_entries(vec![self])
    }

    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>> {
        if item.blocks.is_empty() {
            return Ok(None);
        }
        splice_blocks(source, item.content.clone(), &item.blocks, self, new).map(Some)
    }

    fn as_text(&self) -> Option<&Paragraph> {
        match self.as_slice() {
            [text @ Paragraph::Text { .. }] => Some(text),
            _ => None,
        }
    }
}

impl Entry for ChecklistItem {
    fn is_kept(&self) -> bool {
        !self.children.is_empty() || self.content.iter().any(|span| !span.is_content_empty())
    }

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

    fn into_list(self) -> Paragraph {
        Paragraph::new_checklist().with_checklist_items(vec![self])
    }

    fn splice(&self, source: &str, item: &SourceItem, new: &Self) -> io::Result<Option<String>> {
        let (Some(checkbox), Some(text)) = (&item.checkbox, item.blocks.first()) else {
            return Ok(None);
        };
        // The box has to be right in front of the text.
        let is_simple = text.content.start <= checkbox.start
            && checkbox.end <= text.content.end
            && source[text.content.start..checkbox.start].trim().is_empty();
        if !is_simple || item.blocks.len() != 1 + usize::from(!self.children.is_empty()) {
            return Ok(None);
        }

        let mut output = source[item.content.start..checkbox.start].to_string();
        let tag = &source[checkbox.clone()];
        if self.checked == new.checked {
            output.push_str(tag);
        } else {
            output.push_str(&with_checked(tag, new.checked));
        }
        let content = checkbox.end..text.content.end;
        if self.content == new.content {
            output.push_str(&source[content]);
        } else {
            let paragraph = Paragraph::new_text().with_content(new.content.clone());
            let indent = indentation(source, checkbox.start);
            let text = rewrap(source, content, &paragraph, indent)?;
            if !text.starts_with(char::is_whitespace) {
                output.push(' ');
            }
            output.push_str(&text);
        }

        let children = |item: &ChecklistItem| {
            Paragraph::new_checklist().with_checklist_items(item.children.clone())
        };
        match item.blocks.get(1) {
            Some(block) => {
                let mut block = block.clone();
                block.paragraphs = 0..1;
                output.push_str(&splice_blocks(
                    source,
                    text.content.end..item.content.end,
                    &[block],
                    &[children(self)],
                    &[children(new)],
                )?);
            }
            None => {
                output.push_str(&source[text.content.end..text.range.end]);
                if !new.children.is_empty() {
                    let indent = indentation(source, item.range.start);
                    let line_break = line_break(source);
                    let list = render(&children(new), &format!("{indent}  "), MAX_WIDTH, source)?;
                    output.push_str(&format!("{line_break}{indent}  {list}{line_break}{indent}"));
                    output.push_str(source[text.range.end..item.content.end].trim_start());
                } else {
                    output.push_str(&source[text.range.end..item.content.end]);
                }
            }
        }
        Ok(Some(output))
    }

    fn as_text(&self) -> Option<&Paragraph> {
        None
    }
}

/// Adds or removes the attribute that checks a box.
fn with_checked(tag: &str, checked: bool) -> String {
    let lowercase = tag.to_ascii_lowercase();
    let attribute = lowercase
        .match_indices("checked")
        .map(|(at, _)| at)
        .find(|&at| {
            lowercase[..at].ends_with(char::is_whitespace)
                && lowercase[at + 7..]
                    .starts_with(|ch: char| ch.is_whitespace() || "=/>".contains(ch))
        });
    if checked {
        let end = tag.trim_end_matches(['>', '/']).trim_end().len();
        return format!("{} checked{}", &tag[..end], &tag[end..]);
    }
    let Some(start) = attribute else {
        return tag.to_string();
    };
    let mut end = start + "checked".len();
    if let Some(value) = tag[end..].strip_prefix('=') {
        end += 1 + match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].find(quote).map_or(value.len(), |at| at + 2),
            _ => value
                .find(|ch: char| ch.is_whitespace() || "/>".contains(ch))
                .unwrap_or(value.len()),
        };
    }
    format!("{}{}", tag[..start].trim_end(), &tag[end..])
}

fn splice_items<T: Entry>(
    source: &str,
    range: Range<usize>,
    items: &[SourceItem],
    old: &[T],
    new: &[T],
) -> io::Result<String> {
    let new: Vec<T> = new
        .iter()
        .filter(|entry| entry.is_kept() || old.contains(entry))
        .cloned()
        .collect();
    let units: Vec<_> = (0..items.len()).map(|idx| idx..idx + 1).collect();
    let ranges: Vec<_> = items.iter().map(|item| item.range.clone()).collect();
    let ops = plan(&units, old, &new, &T::similarity);
    // Whether the items are as simple as `<li>Text</li>`.
    let are_bare = items
        .iter()
        .flat_map(|item| item.blocks.first())
        .all(|block| block.range == block.content);

    let render_item = |entry: &T, indent: &str| -> io::Result<String> {
        if let (true, Some(text)) = (are_bare, entry.as_text()) {
            let text = render(text, indent, usize::MAX, source)?;
            return Ok(format!("<li>{}</li>", inner_text(&text).trim()));
        }
        // The writer indents items by one more level than the list.
        let outer = indent.strip_suffix("  ").unwrap_or_default();
        let list = render(&entry.clone().into_list(), outer, MAX_WIDTH, source)?;
        Ok(inner_text(&list).trim().to_string())
    };
    assemble(source, range, &ranges, ops, &mut |part, indent| {
        let text = match part {
            Part::Copy(idx) => source[ranges[idx].clone()].to_string(),
            Part::New(new_idx) => render_item(&new[new_idx], indent)?,
            Part::Edit(idx, new_idx) => {
                let (item, new) = (&items[idx], &new[new_idx]);
                let content = match old[idx].splice(source, item, new)? {
                    Some(content) => content,
                    None => inner_text(&render_item(new, indent)?).to_string(),
                };
                format!(
                    "{}{content}{}",
                    &source[item.range.start..item.content.start],
                    &source[item.content.end..item.range.end]
                )
            }
        };
        Ok(Output {
            text,
            is_bare: false,
            is_open: false,
        })
    })
}
