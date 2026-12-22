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
//! See `markdown::parse_with_source` and `markdown::write_spliced`.

use crate::paragraph::Paragraph;
use crate::Document;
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
    /// Indices into [`Document::paragraphs`]. Never empty.
    pub paragraphs: Range<usize>,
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
    /// paragraph of `document` exactly once.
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
        debug_assert_eq!(
            blocks.last().map_or(0, |block| block.paragraphs.end),
            document.paragraphs.len()
        );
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

    /// The blocks of the source, in order.
    pub fn blocks(&self) -> &[SourceBlock] {
        &self.blocks
    }

    /// The source text in front of the content, i.e. the front matter.
    pub(crate) fn preamble(&self) -> &str {
        &self.source[..self.content_start]
    }

    /// The line break used by the source.
    pub(crate) fn line_break(&self) -> &'static str {
        match self.source.find('\n') {
            Some(at) if self.source[..at].ends_with('\r') => "\r\n",
            _ => "\n",
        }
    }
}

/// What [`splice`] needs to know about a format.
pub(crate) trait Syntax {
    /// Writes a single paragraph.
    fn render(&self, paragraph: &Paragraph) -> io::Result<String>;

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

/// What happens to the blocks of the source, in the order of the output.
enum Op {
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
    let is_empty = |paragraph: &&Paragraph| {
        matches!(paragraph, Paragraph::Text { content }
            if content.iter().all(|span| span.is_content_empty()))
    };
    let leading = current.iter().take_while(is_empty).count();
    let trailing = current[leading..].iter().rev().take_while(is_empty).count();
    let current = &current[leading..current.len() - trailing];

    let ops = plan(original, current);
    let mut splicer = Splicer::new(original, syntax);
    for op in ops {
        splicer.apply(op, current)?;
    }
    Ok(splicer.finish())
}

fn plan(original: &SourceDocument, current: &[Paragraph]) -> Vec<Op> {
    let blocks = &original.blocks;
    let paragraphs = &original.document.paragraphs;

    let mut matches = vec![None; paragraphs.len()];
    for (old, new) in diff(paragraphs, current) {
        matches[old] = Some(new);
    }
    // A block is only unchanged if all of its paragraphs are.
    let kept: Vec<Option<usize>> = blocks
        .iter()
        .map(|block| {
            let first = matches[block.paragraphs.start]?;
            block
                .paragraphs
                .clone()
                .enumerate()
                .all(|(idx, old)| matches[old] == Some(first + idx))
                .then_some(first)
        })
        .collect();

    let mut available: Vec<bool> = kept.iter().map(Option::is_none).collect();
    let mut ops = Vec::new();
    let (mut block, mut new) = (0, 0);
    while block < blocks.len() || new < current.len() {
        if let Some(Some(first)) = kept.get(block) {
            if *first == new {
                ops.push(Op::Keep(block));
                new += blocks[block].paragraphs.len();
                block += 1;
                continue;
            }
        }
        // Everything up to the next unchanged block has been edited.
        let block_end = (block..blocks.len())
            .find(|&idx| kept[idx].is_some())
            .unwrap_or(blocks.len());
        let new_end = kept
            .get(block_end)
            .copied()
            .flatten()
            .unwrap_or(current.len());

        let mut start = new;
        while new < new_end {
            let moved = (0..blocks.len()).find(|&idx| {
                let range = &blocks[idx].paragraphs;
                available[idx]
                    && new + range.len() <= new_end
                    && paragraphs[range.clone()] == current[new..new + range.len()]
            });
            if let Some(idx) = moved {
                available[idx] = false;
                // What was edited before the moved block takes the place of the
                // blocks in front of its former position, if it is in this run.
                let split = if (block..block_end).contains(&idx) {
                    idx
                } else if start == new {
                    block
                } else {
                    block_end
                };
                pair_up(original, current, block..split, start..new, &mut ops);
                block = split;
                ops.push(Op::Move(idx));
                new += blocks[idx].paragraphs.len();
                start = new;
            } else {
                new += 1;
            }
        }
        pair_up(
            original,
            current,
            block..block_end,
            start..new_end,
            &mut ops,
        );
        block = block_end;
        new = new_end;
    }
    ops
}

/// Decides which edited paragraph takes the place of which block, preferring
/// pairs of the same type.
fn pair_up(
    original: &SourceDocument,
    current: &[Paragraph],
    blocks: Range<usize>,
    new: Range<usize>,
    ops: &mut Vec<Op>,
) {
    /// Beyond this many combinations, blocks are paired by position alone.
    const MAX_COMBINATIONS: usize = 1_000_000;

    let (rows, cols) = (blocks.len(), new.len());
    let score = |row: usize, col: usize| -> u32 {
        let old = &original.blocks[blocks.start + row].paragraphs;
        let old = &original.document.paragraphs[old.start];
        if old.paragraph_type() == current[new.start + col].paragraph_type() {
            3
        } else {
            1
        }
    };
    let mut best = Vec::new();
    if rows.saturating_mul(cols) <= MAX_COMBINATIONS {
        best = vec![vec![0u32; cols + 1]; rows + 1];
        for row in (0..rows).rev() {
            for col in (0..cols).rev() {
                best[row][col] = (best[row + 1][col + 1] + score(row, col))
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
            ops.push(Op::Delete(blocks.start + row));
            row += 1;
        } else if best.is_empty() || best[row][col] == best[row + 1][col + 1] + score(row, col) {
            ops.push(Op::Replace(blocks.start + row, new.start + col));
            row += 1;
            col += 1;
        } else if best[row][col] == best[row + 1][col] {
            ops.push(Op::Delete(blocks.start + row));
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
    original: &'a SourceDocument,
    syntax: &'a dyn Syntax,
    line_break: &'static str,
    out: String,
    /// End of the source that has been dealt with.
    position: usize,
    /// The gap since the last block in `out`.
    gap: String,
    /// Whether a block was left out since the last block in `out`.
    deleted: bool,
    /// Whether the last block in `out` is new, or of a different type than the
    /// one it replaces.
    reshaped: bool,
    previous: Option<Previous>,
}

impl<'a> Splicer<'a> {
    fn new(original: &'a SourceDocument, syntax: &'a dyn Syntax) -> Self {
        Self {
            original,
            syntax,
            line_break: original.line_break(),
            out: String::new(),
            position: original.content_start,
            gap: String::new(),
            deleted: false,
            reshaped: false,
            previous: None,
        }
    }

    fn apply(&mut self, op: Op, current: &[Paragraph]) -> io::Result<()> {
        let blocks = &self.original.blocks;
        let paragraphs = &self.original.document.paragraphs;
        match op {
            Op::Delete(block) => {
                self.advance(blocks[block].range.clone());
                self.deleted = true;
            }
            Op::Keep(block) => {
                let SourceBlock {
                    range,
                    paragraphs: p,
                } = &blocks[block];
                self.advance(range.clone());
                let text = &self.original.source[range.clone()];
                self.push(
                    text,
                    &paragraphs[p.start],
                    &paragraphs[p.end - 1],
                    false,
                    false,
                );
            }
            Op::Move(block) => {
                let SourceBlock {
                    range,
                    paragraphs: p,
                } = &blocks[block];
                let text = &self.original.source[range.clone()];
                self.push(
                    text,
                    &paragraphs[p.start],
                    &paragraphs[p.end - 1],
                    false,
                    true,
                );
            }
            Op::Replace(block, new) => {
                let SourceBlock {
                    range,
                    paragraphs: p,
                } = &blocks[block];
                self.advance(range.clone());
                let text = self.render(&current[new])?;
                // An empty paragraph consists of nothing but the lines around it.
                let same_type = p.len() == 1
                    && !text.is_empty()
                    && paragraphs[p.start].paragraph_type() == current[new].paragraph_type();
                self.push(&text, &current[new], &current[new], true, !same_type);
            }
            Op::Insert(new) => {
                let text = self.render(&current[new])?;
                if text.is_empty() && !matches!(current[new], Paragraph::Text { .. }) {
                    // A list without items, for example.
                    return Ok(());
                }
                self.push(&text, &current[new], &current[new], true, true);
            }
        }
        Ok(())
    }

    fn render(&self, paragraph: &Paragraph) -> io::Result<String> {
        let mut text = self.syntax.render(paragraph)?;
        text.truncate(text.trim_end_matches('\n').len());
        if self.line_break != "\n" {
            text = text.replace('\n', self.line_break);
        }
        Ok(text)
    }

    /// Moves on to the end of the given block, adding what's in front of it to
    /// the current gap.
    fn advance(&mut self, block: Range<usize>) {
        let gap = &self.original.source[self.position..block.start];
        self.extend_gap(gap);
        self.position = block.end;
    }

    fn extend_gap(&mut self, gap: &str) {
        if std::mem::take(&mut self.deleted) {
            // Two gaps meet where a block has been, but only one is needed.
            if self.previous.is_none() && self.gap.trim().is_empty() {
                self.gap.push_str(gap.trim_start());
            } else {
                self.gap.truncate(self.gap.trim_end().len());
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
        let mut gap = std::mem::take(&mut self.gap);
        if self.deleted {
            // The next gap is still to come, so this one needs no line breaks at
            // its end other than those added below.
            gap.truncate(gap.trim_end().len());
            self.deleted = false;
        }
        let first_line = text.lines().next().unwrap_or_default();
        if let Some(previous) = &self.previous {
            if self.reshaped || reshaped || rewritten || previous.rewritten {
                let pair = (
                    (&previous.paragraph, previous.first_line.as_str()),
                    (first, first_line),
                );
                if self.reshaped || reshaped || self.syntax.needs_blank_line(pair.0, pair.1) {
                    self.ensure_blank_lines(&mut gap, true);
                }
                if gap.trim().is_empty() {
                    if let Some(separator) = self.syntax.separator(pair.0, pair.1) {
                        gap = format!("{0}{0}{separator}{0}{0}", self.line_break);
                    }
                }
            }
        } else if reshaped || self.reshaped {
            if gap.trim().is_empty() {
                gap.clear();
                if self.original.content_start > 0 {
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

    /// Makes sure there is a blank line at the end of the gap and, if there is a
    /// block in front of it, at the start as well.
    fn ensure_blank_lines(&self, gap: &mut String, start: bool) {
        let count = |space: &str| space.matches('\n').count();
        if gap.trim().is_empty() {
            if count(gap) < 2 {
                *gap = self.line_break.repeat(2);
            }
            return;
        }
        let trailing = count(&gap[gap.trim_end().len()..]);
        for _ in trailing..2 {
            gap.push_str(self.line_break);
        }
        if start {
            let leading = count(&gap[..gap.len() - gap.trim_start().len()]);
            for _ in leading..2 {
                gap.insert_str(0, self.line_break);
            }
        }
    }

    fn finish(mut self) -> String {
        let tail = &self.original.source[self.position..];
        self.extend_gap(tail);
        let mut gap = std::mem::take(&mut self.gap);
        if self.previous.is_some() && self.reshaped {
            if !gap.trim().is_empty() {
                let trailing = gap[gap.trim_end().len()..].to_string();
                self.ensure_blank_lines(&mut gap, true);
                gap.truncate(gap.trim_end().len());
                gap.push_str(&trailing);
            } else if !gap.contains('\n') {
                gap = self.line_break.to_string();
            }
        }
        self.out.push_str(&gap);
        self.out
    }
}

/// The pairs of equal elements that remain when `old` is turned into `new` with
/// as few insertions and deletions as possible (Myers' algorithm).
fn diff<T: PartialEq>(old: &[T], new: &[T]) -> Vec<(usize, usize)> {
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
