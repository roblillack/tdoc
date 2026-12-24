//! Saving an edited document without touching the source of what wasn't edited.
//!
//! A [`Document`] holds less than the file it was read from: comments, the
//! spelling of a list marker, the language of a code block and everything else
//! the document model has no place for is lost when the document is written from
//! scratch. A [`SourceDocument`] keeps the original text along with a map from
//! its byte ranges to the paragraphs that were read from them. Comparing its
//! document to an edited copy then tells which paragraphs need to be written
//! anew; the text of all others is copied as it is.
//!
//! See `markdown::parse_with_source` and `markdown::write_spliced`, their
//! counterparts in `asciidoc`, as well as
//! [`html::parse_with_source`](crate::html::parse_with_source) and
//! [`html::write_spliced`](crate::html::write_spliced).

use crate::paragraph::{Paragraph, ParagraphType};
use crate::{ChecklistItem, Document, InlineStyle, Span};
use std::io;
use std::ops::Range;

/// A stretch of source text and the top-level paragraphs that were read from it.
///
/// Usually this is a single paragraph, but one block of source can also turn
/// into several of them, for example a list that mixes plain and task items.
/// Source text that belongs to no block, such as a comment or a link reference
/// definition, has no representation in the document at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBlock {
    /// Byte range in the source, without the line break that ends the block.
    pub range: Range<usize>,
    /// The part of `range` without the tags around it, if the format has any.
    pub(crate) content: Range<usize>,
    /// Indices into [`Document::paragraphs`], or into the paragraphs of the
    /// container the block is in. Never empty.
    pub paragraphs: Range<usize>,
    /// What the block is made of, if it is a container.
    pub(crate) inner: Inner,
}

impl SourceBlock {
    /// Moves all ranges further into the source.
    pub(crate) fn shift(&mut self, offset: usize) {
        let shift = |range: &mut Range<usize>| {
            range.start += offset;
            range.end += offset;
        };
        shift(&mut self.range);
        shift(&mut self.content);
        match &mut self.inner {
            Inner::Opaque => {}
            Inner::Blocks(blocks) | Inner::Group(blocks) => {
                blocks.iter_mut().for_each(|block| block.shift(offset));
            }
            Inner::Items(items) => {
                for item in items {
                    shift(&mut item.range);
                    shift(&mut item.content);
                    item.checkbox.iter_mut().for_each(shift);
                    item.blocks.iter_mut().for_each(|block| block.shift(offset));
                }
            }
            Inner::Titled { title, body } => {
                shift(title);
                body.shift(offset);
            }
            Inner::Definitions(items) => {
                for item in items {
                    shift(&mut item.range);
                    item.terms.iter_mut().for_each(shift);
                    item.blocks.iter_mut().for_each(|block| block.shift(offset));
                }
            }
            Inner::Rows(rows) => {
                for row in rows {
                    row.range.iter_mut().for_each(shift);
                    row.cells.iter_mut().for_each(|cell| shift(&mut cell.range));
                }
            }
        }
    }
}

/// The parts of a container that can be replaced one by one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Inner {
    /// Not a container, or one that can only be replaced as a whole.
    Opaque,
    /// The blocks of a quote.
    Blocks(Vec<SourceBlock>),
    /// The blocks of something that has no equivalent in the document. They refer
    /// to the paragraphs of the block itself.
    Group(Vec<SourceBlock>),
    /// The items of a list.
    Items(Vec<SourceItem>),
    /// A block with a title, which is a paragraph of its own in the document.
    Titled {
        title: Range<usize>,
        body: Box<SourceBlock>,
    },
    /// The items of a definition list.
    Definitions(Vec<SourceDefinition>),
    /// The rows of a table.
    Rows(Vec<SourceRow>),
}

/// The source of a definition list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceDefinition {
    pub range: Range<usize>,
    pub terms: Vec<Range<usize>>,
    /// The blocks of the definition.
    pub blocks: Vec<SourceBlock>,
}

/// The source of a table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRow {
    /// `None` if the row shares its lines with another one.
    pub range: Option<Range<usize>>,
    /// Whether there's a cell in the row above that reaches into this one.
    pub is_attached: bool,
    pub cells: Vec<SourceCell>,
}

/// The source of a table cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceCell {
    /// The text of the cell.
    pub range: Range<usize>,
    /// Index into the cells of the row in the document.
    pub column: usize,
    /// The style the whole cell is formatted in.
    pub style: InlineStyle,
}

/// The source of a list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceItem {
    /// From the marker to the end of the content.
    pub range: Range<usize>,
    /// The part of `range` without the tags around it, if the format has any.
    pub content: Range<usize>,
    /// The box of a task item, including the brackets.
    pub checkbox: Option<Range<usize>>,
    /// Empty if the item can only be replaced as a whole.
    pub blocks: Vec<SourceBlock>,
}

/// A [`Document`] together with the source text it was parsed from.
#[derive(Debug, Clone)]
pub struct SourceDocument {
    source: String,
    /// Where the content starts, after any front matter.
    content_start: usize,
    document: Document,
    blocks: Vec<SourceBlock>,
}

impl SourceDocument {
    /// `blocks` have to be in order, must not overlap, and must cover every
    /// paragraph of `document` exactly once. Only the footnotes at the end of an
    /// AsciiDoc document have none, because their source is where they are referred to.
    pub(crate) fn new(
        source: String,
        content_start: usize,
        document: Document,
        blocks: Vec<SourceBlock>,
    ) -> Self {
        debug_assert!(blocks
            .windows(2)
            .all(|pair| pair[0].range.end <= pair[1].range.start
                && pair[0].paragraphs.end == pair[1].paragraphs.start));
        let covered = blocks.last().map_or(0, |block| block.paragraphs.end);
        debug_assert!(document.paragraphs[covered..]
            .iter()
            .all(|paragraph| matches!(paragraph, Paragraph::Footnote { .. })));
        Self {
            source,
            content_start,
            document,
            blocks,
        }
    }

    /// The source text, exactly as it was read.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The document as it was parsed from the source.
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// The blocks of the source, in order. The footnotes at the end of an AsciiDoc
    /// document are not a part of any.
    pub fn blocks(&self) -> &[SourceBlock] {
        &self.blocks
    }

    /// The source text in front of the content, i.e. the front matter.
    pub(crate) fn preamble(&self) -> &str {
        &self.source[..self.content_start]
    }
}

/// The line break used by `source`.
pub(crate) fn line_break(source: &str) -> &'static str {
    match source.find('\n') {
        Some(at) if source[..at].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

/// What a line that continues the block starting at `position` has to start with:
/// the text in front of the block, with list markers replaced by spaces.
pub(crate) fn line_prefix(source: &str, position: usize) -> String {
    let line_start = source[..position].rfind('\n').map_or(0, |at| at + 1);
    source[line_start..position]
        .chars()
        .map(|ch| if matches!(ch, '>' | '\t') { ch } else { ' ' })
        .collect()
}

/// What [`splice`] needs to know about a format.
pub(crate) trait Syntax {
    /// Writes a single paragraph. All lines but the first start with `prefix`.
    fn render(&self, paragraph: &Paragraph, prefix: &str) -> io::Result<String>;

    /// Writes an edited version of a container by replacing only those of its
    /// parts that were edited. Returns `None` if that's not possible.
    fn splice_inside(
        &self,
        source: &str,
        block: &SourceBlock,
        old: &Paragraph,
        new: &Paragraph,
    ) -> io::Result<Option<String>>;

    /// Whether blocks that turned into several paragraphs can be edited, in which
    /// case they are passed to [`splice_group`](Self::splice_group).
    fn has_groups(&self) -> bool {
        false
    }

    /// Like [`splice_inside`](Self::splice_inside), but for a block that turned
    /// into several paragraphs. Some of them may be missing in `new`.
    fn splice_group(
        &self,
        _source: &str,
        _block: &SourceBlock,
        _old: &[Paragraph],
        _new: &[Paragraph],
    ) -> io::Result<Option<String>> {
        Ok(None)
    }

    /// Adapts a block to a place where it hasn't been before. `gaps` is everything in
    /// front of it that doesn't belong to a block, but may contain the start of
    /// something that does.
    fn adapt(&self, text: &str, _gaps: &str) -> String {
        text.to_string()
    }

    /// Whether something in a gap keeps two blocks apart that need a
    /// [`separator`](Self::separator).
    fn separates(&self, gap: &str) -> bool {
        !is_blank(gap)
    }

    /// Whether a gap that isn't empty ends the block in front of it. `None` if it takes
    /// blank lines on both sides to be sure.
    fn ends_block(&self, _gap: &str) -> Option<bool> {
        None
    }

    /// Whether the second block could be read as a part of the first one if there
    /// is just a line break between them. Gets both of them along with their first
    /// line of text.
    fn needs_blank_line(&self, previous: (&Paragraph, &str), next: (&Paragraph, &str)) -> bool;

    /// Something to put between two blocks that would be read as one otherwise.
    /// Gets both of them along with their first line of text.
    fn separator(
        &self,
        previous: (&Paragraph, &str),
        next: (&Paragraph, &str),
    ) -> Option<&'static str>;
}

/// What happens to the parts of the source, in the order of the output.
pub(crate) enum Op {
    /// Copy the block, which is unchanged.
    Keep(usize),
    /// Write the paragraph in place of the block.
    Replace(usize, usize),
    /// Leave out the block.
    Delete(usize),
    /// Write a paragraph that has no counterpart in the source.
    Insert(usize),
    /// Copy a block from its original place to this one.
    Move(usize),
}

/// Writes `current`, copying everything that is unchanged from the source.
/// Returns the content only, without the front matter.
pub(crate) fn splice(
    original: &SourceDocument,
    current: &[Paragraph],
    syntax: &dyn Syntax,
) -> io::Result<String> {
    // Empty paragraphs at either end can't be expressed as blank lines *between*
    // two blocks. Writing them would add more blank lines on every save.
    let leading = current.iter().take_while(|p| is_empty(p)).count();
    let trailing = current[leading..]
        .iter()
        .rev()
        .take_while(|p| is_empty(p))
        .count();
    let container = Container {
        source: &original.source,
        range: original.content_start..original.source.len(),
        blocks: &original.blocks,
        paragraphs: &original.document.paragraphs,
        prefix: String::new(),
        kind: ContainerKind::Document,
    };
    splice_blocks(
        &container,
        &current[leading..current.len() - trailing],
        syntax,
    )
}

/// Whether this is a paragraph without any text.
pub(crate) fn is_empty(paragraph: &Paragraph) -> bool {
    // A link can show its target.
    let is_empty =
        |span: &Span| span.is_content_empty() && span.link_target.is_none() && span.raw.is_none();
    matches!(paragraph, Paragraph::Text { content } if content.iter().all(is_empty))
}

/// A stretch of source text that consists of blocks.
pub(crate) struct Container<'a> {
    pub source: &'a str,
    /// The part of `source` to write.
    pub range: Range<usize>,
    pub blocks: &'a [SourceBlock],
    /// The paragraphs that `blocks` refer to.
    pub paragraphs: &'a [Paragraph],
    /// What each line starts with.
    pub prefix: String,
    pub kind: ContainerKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainerKind {
    Document,
    Quote,
    ListItem,
}

/// Writes the content of `container` with its paragraphs replaced by `current`.
pub(crate) fn splice_blocks(
    container: &Container,
    current: &[Paragraph],
    syntax: &dyn Syntax,
) -> io::Result<String> {
    let units: Vec<_> = container
        .blocks
        .iter()
        .map(|block| block.paragraphs.clone())
        .collect();
    let ops = plan(&units, container.paragraphs, current, &similarity);
    let mut splicer = Splicer::new(container, syntax);
    if syntax.has_groups() {
        for (op, count) in group(ops, &units, container.paragraphs, current) {
            splicer.apply(op, count, current)?;
        }
    } else {
        for op in ops {
            splicer.apply(op, 1, current)?;
        }
    }
    Ok(splicer.finish())
}

/// Finds out where all paragraphs of a unit have been replaced by the same number
/// of paragraphs of the same types. Returns the operations along with the number
/// of new paragraphs they are about.
pub(crate) fn group(
    ops: Vec<Op>,
    units: &[Range<usize>],
    old: &[Paragraph],
    new: &[Paragraph],
) -> Vec<(Op, usize)> {
    let mut output = Vec::new();
    let mut ops = ops.into_iter().peekable();
    while let Some(op) = ops.next() {
        let (Op::Replace(unit, first), true) = (&op, ops.peek().is_some()) else {
            output.push((op, 1));
            continue;
        };
        let (unit, first) = (*unit, *first);
        let len = units[unit].len();
        let types_match = new.get(first..first + len).is_some_and(|new| {
            let mut pairs = old[units[unit].clone()].iter().zip(new);
            pairs.all(|(old, new)| is_alike(old, new))
        });
        let mut count = 1;
        let mut deleted = Vec::new();
        while types_match && count < len {
            match ops.peek() {
                Some(Op::Insert(new)) if *new == first + count => {}
                Some(Op::Replace(other, new)) if *new == first + count => {
                    deleted.push((Op::Delete(*other), 1));
                }
                _ => break,
            }
            ops.next();
            count += 1;
        }
        if count < len && len == 2 {
            // Something may have come between a title and its block. The block is what
            // there's more to lose from.
            let body = &old[units[unit].end - 1];
            let is_text = matches!(body, Paragraph::Text { .. });
            if let Some((Op::Insert(new_body), _)) = output.last() {
                if new[*new_body] == *body {
                    // They have changed places.
                    let new_body = *new_body;
                    output.pop();
                    output.push((Op::Replace(unit, new_body), 1));
                    output.push((Op::Insert(first), 1));
                    continue;
                }
            }
            let mut inserted = Vec::new();
            while let Some(Op::Insert(_)) = ops.peek() {
                inserted.extend(ops.next());
            }
            let place = inserted.iter().position(|op| {
                matches!(op, Op::Insert(idx) if new[*idx] == *body
                    || !is_text && is_alike(&new[*idx], body))
            });
            if place.is_some() {
                output.push((Op::Insert(first), 1));
            } else {
                output.push((op, 1));
            }
            for (idx, op) in inserted.into_iter().enumerate() {
                output.push(match op {
                    Op::Insert(new) if place == Some(idx) => (Op::Replace(unit, new), 1),
                    op => (op, 1),
                });
            }
            continue;
        }
        output.push((op, count));
        output.extend(deleted);
    }
    output
}

/// Puts together the items of a list, or anything else that has one part after
/// the other. `items` are their places in `range`, and `write` returns the text
/// for an operation and the index the item has in the output.
pub(crate) fn join_items(
    source: &str,
    range: &Range<usize>,
    items: &[Range<usize>],
    new_gap: &str,
    ops: Vec<Op>,
    write: &mut dyn FnMut(&Op, usize) -> io::Result<String>,
) -> io::Result<String> {
    let (Some(first), Some(last)) = (items.first(), items.last()) else {
        return Ok(source[range.clone()].to_string());
    };
    let mut output = source[range.start..first.start].to_string();
    let mut position = first.start;
    // The source between the last item in the output and the next one.
    let mut gap = String::new();
    let mut deleted = false;
    let mut count = 0;
    for op in ops {
        if let Op::Delete(index) | Op::Keep(index) | Op::Replace(index, _) = op {
            if std::mem::take(&mut deleted) {
                gap.truncate(trim_blank_end(&gap).len());
            }
            gap.push_str(&source[position..items[index].start]);
            position = items[index].end;
        }
        if matches!(op, Op::Delete(_)) {
            deleted = true;
            continue;
        }
        let text = write(&op, count)?;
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
            gap = new_gap.to_string();
        }
        output.push_str(&gap);
        output.push_str(&text);
        gap.clear();
        count += 1;
    }
    output.push_str(trim_blank_end(&gap));
    output.push_str(&source[last.end..range.end]);
    Ok(output)
}

/// Decides what to do with the parts of the source to get from `old` to `new`.
/// Each of the `units` is a range of `old` that can only be kept as a whole.
/// `similarity` tells how well one element can take the place of another.
pub(crate) fn plan<T: PartialEq>(
    units: &[Range<usize>],
    old: &[T],
    new: &[T],
    similarity: &dyn Fn(&T, &T) -> u32,
) -> Vec<Op> {
    let mut matches = vec![None; old.len()];
    for (old, new) in diff(old, new) {
        matches[old] = Some(new);
    }
    let kept: Vec<Option<usize>> = units
        .iter()
        .map(|unit| {
            let first = matches[unit.start]?;
            unit.clone()
                .enumerate()
                .all(|(idx, old)| matches[old] == Some(first + idx))
                .then_some(first)
        })
        .collect();

    let mut available: Vec<bool> = kept.iter().map(Option::is_none).collect();
    let mut ops = Vec::new();
    let (mut unit, mut position) = (0, 0);
    while unit < units.len() || position < new.len() {
        if let Some(Some(first)) = kept.get(unit) {
            if *first == position {
                ops.push(Op::Keep(unit));
                position += units[unit].len();
                unit += 1;
                continue;
            }
        }
        // Everything up to the next unchanged unit has been edited.
        let unit_end = (unit..units.len())
            .find(|&idx| kept[idx].is_some())
            .unwrap_or(units.len());
        let end = kept.get(unit_end).copied().flatten().unwrap_or(new.len());

        let pair_up = |units_range: Range<usize>, new_range: Range<usize>, ops: &mut Vec<Op>| {
            let score = |row: usize, col: usize| {
                similarity(
                    &old[units[units_range.start + row].start],
                    &new[new_range.start + col],
                )
            };
            align(units_range.clone(), new_range.clone(), &score, ops);
        };
        let mut start = position;
        while position < end {
            let moved = (0..units.len()).find(|&idx| {
                let len = units[idx].len();
                available[idx]
                    && position + len <= end
                    && old[units[idx].clone()] == new[position..position + len]
            });
            if let Some(idx) = moved {
                available[idx] = false;
                // What was edited before the moved unit takes the place of the
                // units in front of its former position, if it is in this run.
                let split = if (unit..unit_end).contains(&idx) {
                    idx
                } else if start == position {
                    unit
                } else {
                    unit_end
                };
                pair_up(unit..split, start..position, &mut ops);
                unit = split;
                ops.push(Op::Move(idx));
                position += units[idx].len();
                start = position;
            } else {
                position += 1;
            }
        }
        pair_up(unit..unit_end, start..end, &mut ops);
        unit = unit_end;
        position = end;
    }
    ops
}

/// Whether two paragraphs are of the same type, or are written in the same way: an alert
/// is a quote with something in front of it.
pub(crate) fn is_alike(old: &Paragraph, new: &Paragraph) -> bool {
    let type_of = |paragraph: &Paragraph| match paragraph.paragraph_type() {
        ParagraphType::Alert => ParagraphType::Quote,
        other => other,
    };
    type_of(old) == type_of(new)
}

/// How well one paragraph can take the place of another, from 1 to 400.
/// Paragraphs of the same type always win over those of different ones.
pub(crate) fn similarity(old: &Paragraph, new: &Paragraph) -> u32 {
    fn shared<T: PartialEq>(old: &[T], new: &[T]) -> u32 {
        let common = old.iter().filter(|part| new.contains(part)).count();
        (common * 100 / old.len().max(new.len()).max(1)) as u32
    }

    if !is_alike(old, new) {
        return 1;
    }
    let content = match (old, new) {
        (
            Paragraph::Quote { children: old } | Paragraph::Alert { children: old, .. },
            Paragraph::Quote { children: new } | Paragraph::Alert { children: new, .. },
        ) => shared(old, new),
        (
            Paragraph::Footnote {
                label,
                children: old,
            },
            Paragraph::Footnote {
                label: new_label,
                children: new,
            },
        ) => (shared(old, new) + if label == new_label { 100 } else { 0 }) / 2,
        (Paragraph::Checklist { items: old }, Paragraph::Checklist { items: new }) => {
            shared(old, new)
        }
        (Paragraph::Table { rows: old }, Paragraph::Table { rows: new }) => shared(old, new),
        (Paragraph::DefinitionList { items: old }, Paragraph::DefinitionList { items: new }) => {
            shared(old, new)
        }
        _ if old.is_leaf() => {
            text_similarity(&plain_text(old.content()), &plain_text(new.content()))
        }
        _ => shared(old.entries(), new.entries()),
    };
    300 + content
}

/// Like [`similarity`], but for the entries of lists.
pub(crate) fn entry_similarity(old: &[Paragraph], new: &[Paragraph]) -> u32 {
    let first = match (old.first(), new.first()) {
        (Some(old), Some(new)) => similarity(old, new),
        _ => 0,
    };
    let shared = old.iter().skip(1).filter(|part| new.contains(part));
    1 + first + 100 * shared.count() as u32
}

/// Like [`similarity`], but for the items of checklists.
pub(crate) fn checklist_similarity(old: &ChecklistItem, new: &ChecklistItem) -> u32 {
    let children = old.children.iter();
    let shared = children.filter(|child| new.children.contains(child));
    1 + text_similarity(&plain_text(&old.content), &plain_text(&new.content))
        + 100 * shared.count() as u32
}

pub(crate) fn plain_text(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|span| format!("{}{}", span.text, plain_text(&span.children)))
        .collect()
}

/// How much of the text is the same at the start and the end, from 0 to 100.
pub(crate) fn text_similarity(old: &str, new: &str) -> u32 {
    let (old, new) = (old.as_bytes(), new.as_bytes());
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    ((prefix + suffix) * 100 / old.len().max(new.len()).max(1)) as u32
}

/// Pairs up edited elements with the units they replace, so that the sum of the
/// scores is as high as possible.
fn align(
    units: Range<usize>,
    new: Range<usize>,
    score: &dyn Fn(usize, usize) -> u32,
    ops: &mut Vec<Op>,
) {
    /// Beyond this many combinations, elements are paired by position alone.
    const MAX_COMBINATIONS: usize = 100_000;

    let (rows, cols) = (units.len(), new.len());
    let by_position = rows.saturating_mul(cols) > MAX_COMBINATIONS;
    let mut scores = Vec::new();
    let mut best = Vec::new();
    if !by_position {
        scores = vec![vec![0u32; cols]; rows];
        best = vec![vec![0u32; cols + 1]; rows + 1];
        for row in (0..rows).rev() {
            for col in (0..cols).rev() {
                scores[row][col] = score(row, col);
                best[row][col] = (best[row + 1][col + 1] + scores[row][col])
                    .max(best[row + 1][col])
                    .max(best[row][col + 1]);
            }
        }
    }

    let (mut row, mut col) = (0, 0);
    while row < rows || col < cols {
        if row == rows {
            ops.push(Op::Insert(new.start + col));
            col += 1;
        } else if col == cols {
            ops.push(Op::Delete(units.start + row));
            row += 1;
        } else if by_position || best[row][col] == best[row + 1][col + 1] + scores[row][col] {
            ops.push(Op::Replace(units.start + row, new.start + col));
            row += 1;
            col += 1;
        } else if best[row][col] == best[row + 1][col] {
            ops.push(Op::Delete(units.start + row));
            row += 1;
        } else {
            ops.push(Op::Insert(new.start + col));
            col += 1;
        }
    }
}

/// The last paragraph in the output that isn't empty.
struct Previous {
    paragraph: Paragraph,
    first_line: String,
    /// Whether it was written anew.
    rewritten: bool,
}

/// Assembles the output. Between two blocks there is always some *gap*: at least
/// a line break, but also anything that isn't part of the document.
struct Splicer<'a> {
    container: &'a Container<'a>,
    syntax: &'a dyn Syntax,
    line_break: &'static str,
    out: String,
    /// End of the source that has been dealt with.
    position: usize,
    /// The gap since the last block in `out`.
    gap: String,
    /// All gaps in the source up to `position`.
    gaps: String,
    /// Whether a block was left out since the last block in `out`.
    deleted: bool,
    /// Whether the last block in `out` is new, or of a different type than the
    /// one it replaces.
    reshaped: bool,
    previous: Option<Previous>,
}

impl<'a> Splicer<'a> {
    fn new(container: &'a Container<'a>, syntax: &'a dyn Syntax) -> Self {
        Self {
            container,
            syntax,
            line_break: line_break(container.source),
            out: String::new(),
            position: container.range.start,
            gap: String::new(),
            gaps: String::new(),
            deleted: false,
            reshaped: false,
            previous: None,
        }
    }

    /// `count` is the number of new paragraphs, if there are any.
    fn apply(&mut self, op: Op, count: usize, current: &[Paragraph]) -> io::Result<()> {
        let Container {
            source,
            blocks,
            paragraphs,
            ..
        } = *self.container;
        match op {
            Op::Delete(index) => {
                self.advance(&blocks[index].range);
                self.deleted = true;
            }
            Op::Keep(index) | Op::Move(index) => {
                let is_moved = matches!(op, Op::Move(_));
                let block = &blocks[index];
                if !is_moved {
                    self.advance(&block.range);
                }
                self.push(
                    &source[block.range.clone()],
                    &paragraphs[block.paragraphs.start],
                    &paragraphs[block.paragraphs.end - 1],
                    false,
                    is_moved,
                );
            }
            Op::Replace(index, new) => {
                let (block, group) = (&blocks[index], &current[new..new + count]);
                self.advance(&block.range);
                if block.paragraphs.len() > 1 && self.syntax.has_groups() {
                    let old = &paragraphs[block.paragraphs.clone()];
                    if let Some(text) = self.syntax.splice_group(source, block, old, group)? {
                        self.push(&text, &group[0], &group[count - 1], true, false);
                        return Ok(());
                    }
                    // Without the first one, there might be a way.
                    if let Some(text) = self.syntax.splice_group(source, block, old, &group[1..])? {
                        self.insert(&group[0])?;
                        self.push(&text, &group[1], &group[count - 1], true, true);
                        return Ok(());
                    }
                }
                let new = &current[new];
                let old = &paragraphs[block.paragraphs.start];
                if block.paragraphs.len() == 1 {
                    if let Some(text) = self.syntax.splice_inside(source, block, old, new)? {
                        self.push(&text, new, new, true, false);
                        return Ok(());
                    }
                }
                let text = self.render(new, &line_prefix(source, block.range.start))?;
                // An empty paragraph consists of nothing but the lines around it.
                let same_type =
                    block.paragraphs.len() == 1 && !text.is_empty() && is_alike(old, new);
                self.push(&text, new, new, true, !same_type);
                for new in &group[1..] {
                    self.insert(new)?;
                }
            }
            Op::Insert(new) => self.insert(&current[new])?,
        }
        Ok(())
    }

    fn insert(&mut self, new: &Paragraph) -> io::Result<()> {
        let text = self.render(new, &self.container.prefix)?;
        // It is empty for a list without items, for example.
        if !text.is_empty() || matches!(new, Paragraph::Text { .. }) {
            self.push(&text, new, new, true, true);
        }
        Ok(())
    }

    fn render(&self, paragraph: &Paragraph, prefix: &str) -> io::Result<String> {
        let mut text = self.syntax.render(paragraph, prefix)?;
        text.truncate(text.trim_end_matches('\n').len());
        Ok(with_line_breaks(text, self.line_break))
    }

    /// Moves on to the end of the given block, adding what's in front of it to
    /// the current gap.
    fn advance(&mut self, block: &Range<usize>) {
        let gap = &self.container.source[self.position..block.start];
        self.gaps.push_str(gap);
        self.extend_gap(gap);
        self.position = block.end;
    }

    fn extend_gap(&mut self, gap: &str) {
        if std::mem::take(&mut self.deleted) {
            // Two gaps meet where a block has been, but only one is needed.
            if self.previous.is_none() && is_blank(&self.gap) {
                self.gap.push_str(skip_blank_start(gap));
            } else {
                self.gap.truncate(trim_blank_end(&self.gap).len());
                self.gap.push_str(gap);
            }
            self.reshaped = true;
        } else {
            self.gap.push_str(gap);
        }
    }

    fn push(
        &mut self,
        text: &str,
        first: &Paragraph,
        last: &Paragraph,
        rewritten: bool,
        reshaped: bool,
    ) {
        let adapted;
        let text = if reshaped {
            adapted = self.syntax.adapt(text, &self.gaps);
            &adapted
        } else {
            text
        };
        let mut gap = std::mem::take(&mut self.gap);
        if self.deleted {
            // The next gap is still to come, so this one needs no line breaks at
            // its end other than those added below.
            gap.truncate(trim_blank_end(&gap).len());
            self.deleted = false;
        }
        let first_line = text.lines().next().unwrap_or_default();
        if let Some(previous) = &self.previous {
            if self.reshaped || reshaped || rewritten || previous.rewritten {
                let pair = (
                    (&previous.paragraph, previous.first_line.as_str()),
                    (first, first_line),
                );
                // A list directly below the text of an item is the usual style.
                let nests_list = self.container.kind == ContainerKind::ListItem
                    && matches!(previous.paragraph, Paragraph::Text { .. })
                    && matches!(
                        first,
                        Paragraph::OrderedList { .. }
                            | Paragraph::UnorderedList { .. }
                            | Paragraph::Checklist { .. }
                    );
                if nests_list {
                    if !gap.contains('\n') {
                        gap.push_str(self.line_break);
                        gap.push_str(&self.container.prefix);
                    }
                } else if self.reshaped || reshaped || self.syntax.needs_blank_line(pair.0, pair.1)
                {
                    self.ensure_blank_lines(&mut gap, true);
                }
                if !self.syntax.separates(&gap) {
                    if let Some(separator) = self.syntax.separator(pair.0, pair.1) {
                        let blank = self.blank_line();
                        let gap_before = trim_blank_end(&gap);
                        gap = format!("{gap_before}{blank}{separator}{blank}");
                    }
                }
            }
        } else if reshaped || self.reshaped {
            if is_blank(&gap) {
                gap.clear();
                if self.container.kind == ContainerKind::Document && self.container.range.start > 0
                {
                    gap.push_str(self.line_break);
                }
            } else {
                self.ensure_blank_lines(&mut gap, false);
            }
        }
        self.out.push_str(&gap);
        self.out.push_str(text);
        self.reshaped = reshaped;
        if !text.is_empty() || self.previous.is_none() {
            self.previous = Some(Previous {
                paragraph: last.clone(),
                first_line: first_line.to_string(),
                rewritten,
            });
        }
    }

    /// Everything from the end of one block to the start of another one with a
    /// single blank line in between.
    fn blank_line(&self) -> String {
        let prefix = &self.container.prefix;
        format!("{0}{1}{0}{2}", self.line_break, prefix.trim_end(), prefix)
    }

    /// Makes sure there is a blank line at the end of the gap and, if there is a
    /// block in front of it, at the start as well.
    fn ensure_blank_lines(&self, gap: &mut String, start: bool) {
        let count = |space: &str| space.matches('\n').count();
        if is_blank(gap) {
            if count(gap) < 2 {
                *gap = self.blank_line();
            }
            return;
        }
        if self.syntax.ends_block(gap).is_some() && !gap.ends_with('\n') {
            // The blank lines have been cut off along with a deleted block.
            gap.push_str(&self.blank_line());
        }
        if let Some(ends_block) = self.syntax.ends_block(gap) {
            if start && !ends_block {
                let content = gap.len() - skip_blank_start(gap).len();
                gap.replace_range(..content, &self.blank_line());
            }
            return;
        }
        let content = trim_blank_end(gap).len();
        if count(&gap[content..]) < 2 {
            gap.truncate(content);
            gap.push_str(&self.blank_line());
        }
        if start {
            let content = gap.len() - skip_blank_start(gap).len();
            if count(&gap[..content]) < 2 {
                gap.replace_range(..content, &self.blank_line());
            }
        }
    }

    fn finish(mut self) -> String {
        self.extend_gap(&self.container.source[self.position..self.container.range.end]);
        let mut gap = std::mem::take(&mut self.gap);
        if self.previous.is_some() && self.reshaped {
            if !is_blank(&gap) {
                let trailing = gap[trim_blank_end(&gap).len()..].to_string();
                self.ensure_blank_lines(&mut gap, true);
                gap.truncate(trim_blank_end(&gap).len());
                gap.push_str(&trailing);
            } else if self.container.kind == ContainerKind::Document && !gap.contains('\n') {
                gap = self.line_break.to_string();
            }
        }
        self.out.push_str(&gap);
        self.out
    }
}

pub(crate) fn with_line_breaks(text: String, line_break: &str) -> String {
    if line_break == "\n" {
        text
    } else {
        text.replace('\n', line_break)
    }
}

/// Whether there is nothing but blank lines, which can be a part of a quote.
fn is_blank(gap: &str) -> bool {
    gap.chars().all(|ch| ch.is_whitespace() || ch == '>')
}

/// Cuts off blank lines at the end.
pub(crate) fn trim_blank_end(gap: &str) -> &str {
    let mut rest = gap;
    while let Some(at) = rest.rfind('\n') {
        if !is_blank(&rest[at + 1..]) {
            break;
        }
        rest = &rest[..at];
    }
    rest.trim_end()
}

/// Cuts off blank lines at the start as well as the prefix of the first line that
/// isn't blank.
fn skip_blank_start(gap: &str) -> &str {
    gap.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '>')
}

/// The pairs of equal elements that remain when `old` is turned into `new` with
/// as few insertions and deletions as possible (Myers' algorithm).
pub(crate) fn diff<T: PartialEq>(old: &[T], new: &[T]) -> Vec<(usize, usize)> {
    /// Nothing sensible can be matched between documents that differ in more
    /// places than this, and the memory needed grows with its square.
    const MAX_EDITS: usize = 4000;

    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut pairs: Vec<_> = (0..prefix).map(|idx| (idx, idx)).collect();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];

    // `reach[k]` is how far into `a` one gets on diagonal `x - y = k - offset`.
    let max = (a.len() + b.len()).min(MAX_EDITS);
    let offset = max + 1;
    let mut reach = vec![0usize; 2 * max + 3];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut found = false;
    'search: for edits in 0..=max {
        // Only the diagonals up to `edits` have been touched so far.
        trace.push(reach[offset - edits..=offset + edits].to_vec());
        for k in (offset - edits..=offset + edits).step_by(2) {
            let down = k == offset - edits || (k != offset + edits && reach[k - 1] < reach[k + 1]);
            let mut x = if down { reach[k + 1] } else { reach[k - 1] + 1 };
            // Diagonals that have left the grid can't lead back into it.
            if x > a.len() || x + offset < k || x + offset - k > b.len() {
                reach[k] = x;
                continue;
            }
            let mut y = x + offset - k;
            while x < a.len() && y < b.len() && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            reach[k] = x;
            if x == a.len() && y == b.len() {
                found = true;
                break 'search;
            }
        }
    }

    if found {
        let mut middle = Vec::new();
        let (mut x, mut y) = (a.len(), b.len());
        for (edits, reach) in trace.iter().enumerate().rev() {
            if edits == 0 {
                while x > 0 && y > 0 {
                    x -= 1;
                    y -= 1;
                    middle.push((prefix + x, prefix + y));
                }
                break;
            }
            // Index into `reach`, which starts at diagonal `-edits`.
            let k = x + edits - y;
            let down = k == 0 || (k != 2 * edits && reach[k - 1] < reach[k + 1]);
            let previous_k = if down { k + 1 } else { k - 1 };
            let previous_x = reach[previous_k];
            let previous_y = previous_x + edits - previous_k;
            while x > previous_x && y > previous_y {
                x -= 1;
                y -= 1;
                middle.push((prefix + x, prefix + y));
            }
            (x, y) = (previous_x, previous_y);
        }
        middle.reverse();
        pairs.extend(middle);
    }

    pairs.extend(
        (0..suffix)
            .rev()
            .map(|idx| (old.len() - 1 - idx, new.len() - 1 - idx)),
    );
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Length of the longest common subsequence, the slow and obvious way.
    fn common(a: &[u8], b: &[u8]) -> usize {
        let mut best = vec![vec![0; b.len() + 1]; a.len() + 1];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                best[i][j] = if a[i] == b[j] {
                    best[i + 1][j + 1] + 1
                } else {
                    best[i + 1][j].max(best[i][j + 1])
                };
            }
        }
        best[0][0]
    }

    #[test]
    fn diff_finds_the_longest_common_subsequence() {
        let mut seed = 1u32;
        let mut random = |limit: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % limit
        };
        for _ in 0..5000 {
            let mut sequence = || -> Vec<u8> {
                let len = random(9);
                (0..len).map(|_| random(4) as u8).collect()
            };
            let (a, b) = (sequence(), sequence());
            let pairs = diff(&a, &b);
            assert!(pairs.iter().all(|&(x, y)| a[x] == b[y]), "{a:?} {b:?}");
            assert!(
                pairs.windows(2).all(|p| p[0].0 < p[1].0 && p[0].1 < p[1].1),
                "{a:?} {b:?} {pairs:?}"
            );
            assert_eq!(pairs.len(), common(&a, &b), "{a:?} {b:?}");
        }
    }
}
