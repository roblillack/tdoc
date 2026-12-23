//! Convert between AsciiDoc and FTML [`Document`] trees.
//!
//! Parsing is done by the `asciidoc-parser` crate. Everything AsciiDoc knows but
//! the document model doesn't is mapped to whatever comes closest: admonitions,
//! sidebars and examples become quotes, and block titles become bold paragraphs. Inline markup without an equivalent,
//! such as images and footnotes, keeps its source (see [`Span::raw`]), so
//! [`write`] can put it back.
//!
//! No other files are ever read: an `include::` directive becomes a link to the
//! file it names.

mod footnotes;
mod lines;
mod splice;
mod writer;

pub use splice::write_spliced;
pub use writer::write;

use crate::footnotes::children_with_label;
use crate::metadata::{Metadata, Value};
use crate::source::{
    Inner, SourceBlock, SourceCell, SourceDefinition, SourceDocument, SourceItem, SourceRow,
};
use crate::{
    html, AlertKind, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, SourceFormat,
    Span, TableCell, TableRow,
};
use asciidoc_parser::blocks::{
    AdmonitionBlock, Block, BreakType, ColumnStyle, CompoundDelimitedContext, DataFormat,
    FindBlocks, IsBlock, ListBlock, ListItem, ListItemMarker, ListType, QuoteBlock, QuoteBlockType,
    SimpleBlockStyle, TableBlock, TableCellContent,
};
use asciidoc_parser::document::InterpretedValue;
use asciidoc_parser::inlines::{
    CalloutGuard, CharRef, Footnote, InlineNode, RawForm, Ref, RefVariant, StyleVariant, Styled,
    UiKind,
};
use asciidoc_parser::{HasSpan, Parser};
use lines::Lines;
use std::io::Read;
use std::ops::Range;

/// Parses AsciiDoc into a [`Document`].
///
/// The title of the document becomes a first-level heading, and the attributes set
/// in its header become the [metadata](Document::metadata).
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::{asciidoc, ParagraphType};
///
/// let input = "= Title\n:lang: en\n\n== Section\n\nHello *World*!";
/// let doc = asciidoc::parse(Cursor::new(input)).unwrap();
///
/// assert_eq!(doc.paragraphs[0].paragraph_type(), ParagraphType::Header1);
/// assert_eq!(doc.paragraphs[1].paragraph_type(), ParagraphType::Header2);
/// let meta = doc.metadata.as_ref().unwrap();
/// assert_eq!(meta.get("lang").unwrap().as_str(), Some("en"));
/// ```
pub fn parse<R: Read>(mut reader: R) -> crate::Result<Document> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;
    Ok(build_document(&input).0)
}

/// Parses AsciiDoc and keeps its source, so that [`write_spliced`] can write an
/// edited copy of the document without changing anything that wasn't edited.
pub fn parse_with_source<R: Read>(mut reader: R) -> crate::Result<SourceDocument> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;
    let (document, content_start, blocks) = build_document(&input);
    Ok(SourceDocument::new(input, content_start, document, blocks))
}

/// Returns the document along with the end of its header, and which part of
/// `source` the paragraphs came from. The title is a part of the header.
fn build_document(source: &str) -> (Document, usize, Vec<SourceBlock>) {
    // The parser handles a few constructs differently if there are CRLFs.
    let input = source.replace("\r\n", "\n");
    let parsed = Parser::default().parse(&input);
    let lines = Lines::new(source, &parsed, convert_header(&parsed));

    let header = parsed.header();
    let mut output = Output::new(&lines, false);
    let mut content_start = 0;
    if !header.span().data().trim().is_empty() {
        content_start = lines.range(header.span()).map_or(0, |range| range.end);
    }
    if let Some(title) = header.title_inlines() {
        let start = output.paragraphs.len();
        let title = Paragraph::new_header1().with_content(convert_inlines(title));
        output.paragraphs.push(title);
        let content = header.title_source().and_then(|span| lines.range(span));
        let content = content.unwrap_or(content_start..content_start);
        let range = lines.line_around(content.start);
        output.add_source(start, Some(range), Some(content), Inner::Opaque);
    }
    output.convert_blocks(parsed.child_blocks());

    let first_block = output
        .blocks
        .iter()
        .find(|block| block.range.start >= content_start)
        .map_or(source.len(), |block| block.range.start);
    let content_start = lines::end_of_header(source, content_start, first_block);
    let metadata = lines.metadata.clone();
    let mut paragraphs = output.paragraphs;
    footnotes::extract(&mut paragraphs);
    let document = Document {
        metadata: (!metadata.is_empty()).then_some(metadata),
        paragraphs,
    };
    (document, content_start, output.blocks)
}

fn convert_header(document: &asciidoc_parser::Document) -> Metadata {
    let header = document.header();
    let mut metadata = Metadata::new();

    let mut authors: Vec<Value> = Vec::new();
    for author in header.authors() {
        authors.push(author.name().into());
        if let (1, Some(email)) = (authors.len(), author.email()) {
            metadata.insert("email".to_string(), email.into());
        }
    }
    match authors.len() {
        0 => {}
        1 => {
            metadata.insert("author".to_string(), authors.remove(0));
        }
        _ => {
            metadata.insert("authors".to_string(), Value::Array(authors));
        }
    }

    if let Some(revision) = header.revision_line() {
        let fields = [
            ("revnumber", revision.revnumber()),
            ("revdate", Some(revision.revdate())),
            ("revremark", revision.revremark()),
        ];
        for (name, value) in fields {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                metadata.insert(name.to_string(), value.into());
            }
        }
    }

    for attribute in header.attributes() {
        let name = attribute.name().data().to_string();
        let value = match attribute.value() {
            InterpretedValue::Value(value) if name == "authors" && value.contains("; ") => {
                Value::Array(
                    value
                        .split("; ")
                        .map(|author| author.trim().into())
                        .collect(),
                )
            }
            InterpretedValue::Value(value) => value.as_str().into(),
            InterpretedValue::Set => true.into(),
            InterpretedValue::Unset => false.into(),
        };
        metadata.insert(name, value);
    }
    metadata
}

/// The paragraphs made from the blocks of a container, and where in the source
/// they come from.
struct Output<'a> {
    paragraphs: Vec<Paragraph>,
    blocks: Vec<SourceBlock>,
    lines: &'a Lines<'a>,
    is_list_item: bool,
    /// Whether there's something in it with an unknown source.
    is_incomplete: bool,
}

impl<'l> Output<'l> {
    fn new(lines: &'l Lines<'l>, is_list_item: bool) -> Self {
        Self {
            paragraphs: Vec::new(),
            blocks: Vec::new(),
            lines,
            is_list_item,
            is_incomplete: false,
        }
    }

    /// The content of a container inside of this one.
    fn nested(&self) -> Self {
        Self::new(self.lines, false)
    }

    /// Returns the paragraphs, and what they were made from.
    fn finish(self) -> (Vec<Paragraph>, Inner) {
        let inner = if self.is_incomplete {
            Inner::Opaque
        } else {
            Inner::Blocks(self.blocks)
        };
        (self.paragraphs, inner)
    }

    /// Assigns a part of the source to all paragraphs since `start`.
    fn add_source(
        &mut self,
        start: usize,
        range: Option<Range<usize>>,
        content: Option<Range<usize>>,
        inner: Inner,
    ) {
        let paragraphs = start..self.paragraphs.len();
        if paragraphs.is_empty() {
            return;
        }
        let end = self.blocks.last().map_or(0, |block| block.range.end);
        let range = range.filter(|range| range.start >= end && !range.is_empty());
        self.is_incomplete |= range.is_none();
        let Some(range) = range else {
            // Better to replace too much than to lose track of something.
            if let Some(previous) = self.blocks.last_mut() {
                previous.paragraphs.end = paragraphs.end;
                previous.inner = Inner::Opaque;
                previous.content = previous.range.end..previous.range.end;
            } else {
                self.blocks.push(SourceBlock {
                    range: 0..0,
                    content: 0..0,
                    paragraphs,
                    inner: Inner::Opaque,
                });
            }
            return;
        };
        let content = content
            .filter(|content| range.start <= content.start && content.end <= range.end)
            .unwrap_or(range.end..range.end);
        self.blocks.push(SourceBlock {
            range,
            content,
            paragraphs,
            inner,
        });
    }

    fn convert_blocks<'a, 'src: 'a>(&mut self, blocks: impl IntoIterator<Item = &'a Block<'src>>) {
        for block in blocks {
            self.convert_block(block);
        }
    }

    fn convert_block(&mut self, block: &Block<'_>) {
        if block.raw_context().as_ref() == "comment" {
            return;
        }
        let start = self.paragraphs.len();
        let mut range = self.lines.block_range(block.span());
        let mut title_range = None;
        // The title of a section is not a block title.
        if !matches!(block, Block::Section(_)) {
            if let Some(title) = block.title_content() {
                let title = Span::new_styled(InlineStyle::Bold)
                    .with_children(convert_inlines(title.inlines()));
                self.paragraphs
                    .push(Paragraph::new_text().with_content(vec![title]));
                title_range = block.title_source().map(|span| self.lines.range(span));
            }
        }
        let has_title = self.paragraphs.len() > start;

        let mut content = None;
        let mut inner = Inner::Opaque;
        match block {
            Block::Simple(simple) => {
                let inlines = simple.content().inlines();
                let source = simple.content().original();
                if simple.style() == SimpleBlockStyle::Paragraph {
                    content = self.lines.text_range(source);
                    range = self.lines.text_range(block.span());
                } else {
                    content = self.lines.block_range(source);
                }
                self.paragraphs.push(match simple.style() {
                    SimpleBlockStyle::Paragraph => {
                        Paragraph::new_text().with_content(convert_inlines(inlines))
                    }
                    _ => convert_code(inlines),
                });
            }
            Block::Section(section) => {
                let text = convert_inlines(section.section_title_inlines());
                let heading = match section.level() {
                    0 => Paragraph::new_header1(),
                    1 => Paragraph::new_header2(),
                    2 => Paragraph::new_header3(),
                    3 => Paragraph::new_header4(),
                    4 => Paragraph::new_header5(),
                    _ => Paragraph::new_header6(),
                };
                self.paragraphs.push(heading.with_content(text));
                let title = self.lines.range(section.section_title_source());
                let end = title
                    .as_ref()
                    .map(|title| self.lines.line_around(title.start).end);
                let range = range.zip(end).map(|(range, end)| range.start..end);
                self.add_source(start, range, title, Inner::Opaque);
                self.convert_blocks(section.child_blocks());
                return;
            }
            Block::Preamble(preamble) => return self.convert_blocks(preamble.child_blocks()),
            Block::Media(media) => {
                let target = unescape_target(media.resolved_target());
                let mut span = Span::new_styled(InlineStyle::Link).with_link_target(target);
                if let Some(alt) = media.alt().filter(|alt| !alt.is_empty()) {
                    span.children.push(Span::new_text(alt));
                }
                // The span of the block includes its title and attributes.
                let source = block.span().data().trim_end();
                let source = source.rsplit('\n').next().unwrap_or(source);
                self.paragraphs
                    .push(Paragraph::new_text().with_content(vec![keep_source(span, source)]));
                content = range
                    .as_ref()
                    .map(|range| self.lines.line_around(range.end).start..range.end);
            }
            Block::List(list) => {
                let (paragraph, items) = convert_list(list, self);
                self.paragraphs.push(paragraph);
                inner = items;
            }
            Block::ListItem(item) => return self.convert_blocks(item.child_blocks()),
            Block::RawDelimited(raw) => {
                let inlines = raw.content().inlines();
                if block.raw_context().as_ref() == "pass" {
                    let source = collect_text(inlines);
                    match html::parse(source.as_bytes()) {
                        Ok(document) => self.paragraphs.extend(document.paragraphs),
                        Err(_) => self.paragraphs.push(convert_code(inlines)),
                    }
                    // What's inside is HTML.
                    self.add_source(start, range, None, Inner::Opaque);
                    return;
                }
                self.paragraphs.push(convert_code(inlines));
            }
            Block::CompoundDelimited(compound) => {
                let is_open = compound.context_kind() == CompoundDelimitedContext::Open;
                if is_open && !has_title && !self.is_list_item {
                    return self.convert_blocks(compound.child_blocks());
                }
                let mut nested = self.nested();
                nested.convert_blocks(compound.child_blocks());
                let (paragraphs, blocks) = nested.finish();
                if is_open {
                    self.paragraphs.extend(paragraphs);
                    let inner = match blocks {
                        Inner::Blocks(blocks) if !has_title => Inner::Group(blocks),
                        _ => Inner::Opaque,
                    };
                    self.add_source(start, range, None, inner);
                    return;
                }
                inner = blocks;
                self.paragraphs
                    .push(Paragraph::new_quote().with_children(paragraphs));
            }
            Block::Admonition(admonition) => {
                let (paragraph, blocks) = convert_admonition(admonition, self);
                self.paragraphs.push(paragraph);
                inner = blocks;
            }
            Block::Quote(quote) => {
                let (paragraph, blocks) = convert_quote(quote, self);
                self.paragraphs.push(paragraph);
                inner = blocks;
            }
            Block::Table(table) => {
                let (paragraph, rows) = convert_table(table, self.lines);
                self.paragraphs.push(paragraph);
                inner = rows;
            }
            Block::Break(rule) if rule.kind() == BreakType::Thematic => {
                self.paragraphs.push(Paragraph::HorizontalRule);
            }
            // `Block` is not meant to be matched exhaustively. What's left are page
            // breaks, the table of contents and attributes, which have no content.
            _ => {}
        }

        if has_title && self.paragraphs.len() == start + 2 {
            if let (Some(Some(title)), Some(range)) = (title_range, &range) {
                let content = content.unwrap_or(range.end..range.end);
                let body = Box::new(SourceBlock {
                    range: range.clone(),
                    content,
                    paragraphs: 0..1,
                    inner,
                });
                self.add_source(
                    start,
                    Some(range.clone()),
                    None,
                    Inner::Titled { title, body },
                );
                return;
            }
        }
        self.add_source(start, range, content, inner);
    }
}

/// The paragraphs of something for which the source doesn't matter.
fn convert_to_paragraphs(blocks: &[Block<'_>], lines: &Lines) -> Vec<Paragraph> {
    let mut output = Output::new(lines, false);
    output.convert_blocks(blocks);
    output.paragraphs
}

fn convert_code(inlines: &[InlineNode<'_>]) -> Paragraph {
    let text = collect_text(inlines);
    let content = if text.is_empty() {
        Vec::new()
    } else {
        vec![Span::new_text(text)]
    };
    Paragraph::new_code_block().with_content(content)
}

/// The source of a quote with a single paragraph that has no block of its own.
fn source_of_text(content: Option<Range<usize>>) -> Inner {
    content.map_or(Inner::Opaque, |content| {
        Inner::Blocks(vec![SourceBlock {
            range: content.clone(),
            content,
            paragraphs: 0..1,
            inner: Inner::Opaque,
        }])
    })
}

fn convert_admonition(admonition: &AdmonitionBlock<'_>, output: &Output) -> (Paragraph, Inner) {
    let (children, inner) = if let Some(content) = admonition.content() {
        let spans = convert_inlines(content.inlines());
        (
            vec![Paragraph::new_text().with_content(spans)],
            source_of_text(output.lines.text_range(content.original())),
        )
    } else {
        let mut nested = output.nested();
        nested.convert_blocks(admonition.child_blocks());
        nested.finish()
    };
    let alert = AlertKind::from_name(admonition.variant().style());
    (Paragraph::quote_or_alert(alert, children), inner)
}

fn convert_quote(quote: &QuoteBlock<'_>, output: &Output) -> (Paragraph, Inner) {
    let mut nested = output.nested();
    let mut text_source = None;
    if let Some(content) = quote.content() {
        let is_verse = quote.kind() == QuoteBlockType::Verse;
        let mut converter = InlineConverter {
            keep_line_breaks: is_verse,
            ..Default::default()
        };
        converter.convert(content.inlines());
        nested
            .paragraphs
            .push(Paragraph::new_text().with_content(converter.finish()));
        // The lines of a verse work differently from those of a paragraph.
        text_source = Some(if is_verse {
            Inner::Opaque
        } else {
            source_of_text(output.lines.text_range(content.original()))
        });
    }
    nested.convert_blocks(quote.child_blocks());

    let sources = [quote.attribution_inlines(), quote.citetitle_inlines()];
    let mut attribution = Vec::new();
    for source in sources.into_iter().flatten() {
        let separator = if attribution.is_empty() { "— " } else { ", " };
        attribution.push(Span::new_text(separator));
        attribution.extend(convert_inlines(source));
    }
    if !attribution.is_empty() {
        nested
            .paragraphs
            .push(Paragraph::new_text().with_content(attribution));
    }
    let (children, blocks) = nested.finish();
    let inner = text_source.unwrap_or(blocks);
    (Paragraph::new_quote().with_children(children), inner)
}

fn list_items<'a, 'src>(
    list: &'a ListBlock<'src>,
) -> impl Iterator<Item = &'a ListItem<'src>> + use<'a, 'src> {
    list.child_blocks().filter_map(|block| match block {
        Block::ListItem(item) => Some(item),
        _ => None,
    })
}

/// Converts the blocks of a list item. Also returns their source and, if there is
/// one, that of the text next to the marker.
fn convert_item(
    item: &ListItem<'_>,
    output: &Output,
) -> (Vec<Paragraph>, Option<Vec<SourceBlock>>, Range<usize>) {
    let mut nested = Output::new(output.lines, true);
    nested.convert_blocks(item.child_blocks());
    let (paragraphs, inner) = nested.finish();
    let Inner::Blocks(blocks) = inner else {
        return (paragraphs, None, 0..0);
    };
    let text = match (item.child_blocks().next(), blocks.first()) {
        (Some(Block::Simple(simple)), Some(block))
            if simple.style() == SimpleBlockStyle::Paragraph && block.paragraphs == (0..1) =>
        {
            block.content.clone()
        }
        _ => 0..0,
    };
    (paragraphs, Some(blocks), text)
}

/// From the marker of an item to its end.
fn item_range(item: &ListItem<'_>, lines: &Lines) -> Option<Range<usize>> {
    let marker = lines.range(item.list_item_marker().span())?;
    let range = lines.range(item.span())?;
    (range.start <= marker.start && marker.start < range.end).then_some(marker.start..range.end)
}

/// Looks for the brackets of a checkbox between a marker and the text.
fn checkbox_range(source: &str, range: &Range<usize>, text: &Range<usize>) -> Option<Range<usize>> {
    let end = if text.is_empty() {
        range.end
    } else {
        text.start
    };
    let start = range.start + source.get(range.start..end)?.find('[')?;
    let end = start + source[start..end].find(']')? + 1;
    Some(start..end)
}

fn convert_list(list: &ListBlock<'_>, output: &Output) -> (Paragraph, Inner) {
    match list.kind() {
        ListType::Description => return convert_definition_list(list, output),
        ListType::Unordered => {
            if let Some((items, inner)) = convert_checklist(list, output.lines) {
                return (
                    Paragraph::new_checklist().with_checklist_items(items),
                    inner,
                );
            }
        }
        _ => {}
    }

    let mut sources = Some(Vec::new());
    let mut entries = Vec::new();
    for item in list_items(list) {
        let (mut entry, blocks, text) = convert_item(item, output);
        let mut checkbox = None;
        let range = item_range(item, output.lines);
        // A list that is not a checklist can still have checkboxes.
        if let Some(checked) = item.checkbox() {
            let marker = Span::new_text(if checked { "[x] " } else { "[ ] " });
            match entry.first_mut() {
                Some(Paragraph::Text { content }) if !text.is_empty() => content.insert(0, marker),
                _ => {
                    entry.insert(0, Paragraph::new_text().with_content(vec![marker]));
                    sources = None;
                }
            }
            checkbox = range
                .as_ref()
                .and_then(|range| checkbox_range(output.lines.source, range, &text));
            if checkbox.is_none() {
                sources = None;
            }
        }
        entries.push(entry);
        sources = sources.zip(range).map(|(mut sources, range)| {
            sources.push(SourceItem {
                range,
                content: text,
                checkbox,
                blocks: blocks.unwrap_or_default(),
            });
            sources
        });
    }
    let inner = sources.map_or(Inner::Opaque, Inner::Items);
    let paragraph = if list.kind() == ListType::Unordered {
        Paragraph::new_unordered_list().with_entries(entries)
    } else {
        Paragraph::new_ordered_list().with_entries(entries)
    };
    (paragraph, inner)
}

/// Converts a list to checklist items. Returns `None` if there is anything in it
/// that doesn't fit into a checklist.
fn convert_checklist(list: &ListBlock<'_>, lines: &Lines) -> Option<(Vec<ChecklistItem>, Inner)> {
    if list.kind() != ListType::Unordered {
        return None;
    }
    let mut items = Vec::new();
    let mut sources = Some(Vec::new());
    for item in list_items(list) {
        let mut result = ChecklistItem::new(item.checkbox()?);
        let mut text = 0..0;
        let mut blocks = Vec::new();
        for (idx, block) in item.child_blocks().enumerate() {
            match block {
                Block::Simple(simple)
                    if idx == 0 && simple.style() == SimpleBlockStyle::Paragraph =>
                {
                    result.content = convert_inlines(simple.content().inlines());
                    let source = simple.content().original();
                    text = lines.text_range(source).unwrap_or(0..0);
                }
                Block::List(nested) if nested.title_content().is_none() => {
                    let (children, inner) = convert_checklist(nested, lines)?;
                    let start = result.children.len();
                    result.children.extend(children);
                    match lines.block_range(nested.span()) {
                        Some(range) => blocks.push(SourceBlock {
                            content: range.end..range.end,
                            range,
                            paragraphs: start..result.children.len(),
                            inner,
                        }),
                        None => sources = None,
                    }
                }
                _ => return None,
            }
        }
        items.push(result);
        let range = item_range(item, lines);
        sources = sources.zip(range).map(|(mut sources, range)| {
            sources.push(SourceItem {
                checkbox: checkbox_range(lines.source, &range, &text),
                range,
                content: text,
                blocks,
            });
            sources
        });
    }
    Some((items, sources.map_or(Inner::Opaque, Inner::Items)))
}

fn convert_definition_list(list: &ListBlock<'_>, output: &Output) -> (Paragraph, Inner) {
    let mut items = Vec::new();
    let mut sources = Vec::new();
    let mut is_complete = true;
    let mut current = DefinitionItem::new();
    let mut source: Option<SourceDefinition> = None;
    for item in list_items(list) {
        let range = item_range(item, output.lines);
        is_complete &= range.is_some();
        let range = range.unwrap_or(0..0);
        let source_item = source.get_or_insert_with(|| SourceDefinition {
            range: range.clone(),
            terms: Vec::new(),
            blocks: Vec::new(),
        });
        source_item.range.end = range.end;
        if let ListItemMarker::DefinedTerm { term, .. } = item.list_item_marker() {
            current.add_term(convert_inlines(term.inlines()));
            let term = output.lines.range(term.original());
            is_complete &= term.is_some();
            source_item.terms.extend(term);
        }
        let (paragraphs, blocks, _) = convert_item(item, output);
        current.definition.extend(paragraphs);
        source_item.blocks = blocks.unwrap_or_default();
        // Terms without a definition of their own share the next one.
        if !current.definition.is_empty() || item.has_empty_principal_text() {
            items.push(std::mem::take(&mut current));
            sources.extend(source.take());
        }
    }
    if !current.terms.is_empty() {
        items.push(current);
        sources.extend(source);
    }
    let inner = if is_complete {
        Inner::Definitions(sources)
    } else {
        Inner::Opaque
    };
    (Paragraph::DefinitionList { items }, inner)
}

fn convert_table(table: &TableBlock<'_>, lines: &Lines) -> (Paragraph, Inner) {
    let mut rows = Vec::new();
    let mut sources: Vec<SourceRow> = Vec::new();
    let mut is_complete = table.data_format() == DataFormat::Psv;
    let mut position = 0;
    // For each column, the number of rows a cell from above still reaches into.
    let mut occupied: Vec<usize> = vec![0; table.columns().len()];
    let header = table.header_row();
    let source_rows = header
        .into_iter()
        .chain(table.body_rows())
        .chain(table.footer_row());

    for (row_idx, source_row) in source_rows.enumerate() {
        let is_header_row = header.is_some() && row_idx == 0;
        let mut cells: Vec<TableCell> = Vec::new();
        // The model has no cells that span others, so those get empty cells.
        let fill = |cells: &mut Vec<TableCell>, occupied: &mut Vec<usize>| {
            while let Some(rows_left) = occupied.get_mut(cells.len()).filter(|rows| **rows > 0) {
                *rows_left -= 1;
                cells.push(TableCell::new(is_header_row));
            }
        };
        let mut source_cells = Vec::new();
        let is_attached = occupied.iter().any(|rows| *rows > 0);
        let mut row_range: Option<Range<usize>> = None;
        for source in source_row.cells() {
            fill(&mut cells, &mut occupied);
            let style = source.style();
            let is_header = is_header_row || style == ColumnStyle::Header;
            let content = convert_cell(source.content(), is_header_row, style, lines);
            match cell_range(source, lines) {
                // Cells can be repeated.
                Some((outer, range)) if range.start >= position => {
                    position = range.end.max(range.start + 1);
                    row_range.get_or_insert(outer.clone()).end = outer.end;
                    source_cells.push(SourceCell {
                        range,
                        column: cells.len(),
                        style: match is_header_row {
                            true => InlineStyle::None,
                            false => style_of_column(style),
                        },
                    });
                }
                _ => is_complete = false,
            }
            for column in 0..source.colspan().max(1) {
                if let Some(rows_left) = occupied.get_mut(cells.len()) {
                    *rows_left = source.rowspan().saturating_sub(1);
                }
                let mut cell = TableCell::new(is_header);
                if column == 0 {
                    cell.content = content.clone();
                }
                cells.push(cell);
            }
        }
        fill(&mut cells, &mut occupied);
        // Rows can only be moved around if each of them has its own lines.
        let row_range = row_range.filter(|range| {
            let line_start = lines.line_around(range.start).start;
            let previous = sources.last().and_then(|row| row.cells.last());
            previous.is_none_or(|cell| cell.range.end <= line_start)
        });
        let row_range = row_range.map(|range| lines.line_around(range.start).start..range.end);
        rows.push(TableRow::new().with_cells(cells));
        sources.push(SourceRow {
            range: row_range,
            is_attached,
            cells: source_cells,
        });
    }
    let inner = if is_complete {
        Inner::Rows(sources)
    } else {
        Inner::Opaque
    };
    (Paragraph::Table { rows }, inner)
}

/// The place of a cell in the source, with and without the space around its text.
fn cell_range(
    cell: &asciidoc_parser::blocks::TableCell<'_>,
    lines: &Lines,
) -> Option<(Range<usize>, Range<usize>)> {
    let outer = lines.range(cell.span())?;
    let text = &lines.source[outer.clone()];
    let start = outer.start + text.len() - text.trim_start_matches([' ', '\t']).len();
    let end = outer.start + text.trim_end().len();
    let inner = if start < end {
        start..end
    } else {
        start..start
    };
    Some((outer.start..end.max(outer.start), inner))
}

/// What all of the text in a cell looks like.
fn style_of_column(style: ColumnStyle) -> InlineStyle {
    match style {
        ColumnStyle::Strong => InlineStyle::Bold,
        ColumnStyle::Emphasis => InlineStyle::Italic,
        ColumnStyle::Monospace | ColumnStyle::Literal => InlineStyle::Code,
        _ => InlineStyle::None,
    }
}

fn convert_cell(
    content: &TableCellContent<'_>,
    is_header: bool,
    style: ColumnStyle,
    lines: &Lines,
) -> Vec<Span> {
    let spans = match content {
        TableCellContent::Simple(content) => convert_inlines(content.inlines()),
        TableCellContent::AsciiDoc(cell) => {
            let paragraphs = convert_to_paragraphs(cell.blocks(), lines);
            let mut spans = Vec::new();
            flatten_paragraphs(paragraphs, Some(&lines.metadata), &mut spans);
            spans
        }
        _ => Vec::new(),
    };
    let style = style_of_column(style);
    if is_header || spans.is_empty() || style == InlineStyle::None {
        return spans;
    }
    vec![Span::new_styled(style).with_children(spans)]
}

/// Puts the text of all paragraphs on lines of their own, for places that can't
/// hold paragraphs.
fn flatten_paragraphs(
    paragraphs: Vec<Paragraph>,
    metadata: Option<&Metadata>,
    output: &mut Vec<Span>,
) {
    let mut push_line = |mut content: Vec<Span>| {
        for span in &mut content {
            // The source of a block doesn't work inside of a line.
            if span
                .raw_source(SourceFormat::AsciiDoc)
                .is_some_and(is_block_macro)
            {
                span.raw = None;
            }
        }
        if !content.is_empty() {
            if !output.is_empty() {
                output.push(Span::new_text("\n"));
            }
            output.extend(content);
        }
    };
    for paragraph in paragraphs {
        match paragraph {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content }
            | Paragraph::CodeBlock { content, .. } => push_line(content),
            Paragraph::Quote { .. } | Paragraph::Alert { .. } => {
                let mut spans = Vec::new();
                let children = paragraph.children_with_alert_title(metadata).into_owned();
                flatten_paragraphs(children, metadata, &mut spans);
                push_line(spans);
            }
            Paragraph::OrderedList { entries } => {
                for (idx, entry) in entries.into_iter().enumerate() {
                    let mut spans = Vec::new();
                    flatten_paragraphs(entry, metadata, &mut spans);
                    spans.insert(0, Span::new_text(format!("{}. ", idx + 1)));
                    push_line(spans);
                }
            }
            Paragraph::UnorderedList { entries } => {
                for entry in entries {
                    let mut spans = Vec::new();
                    flatten_paragraphs(entry, metadata, &mut spans);
                    spans.insert(0, Span::new_text("• "));
                    push_line(spans);
                }
            }
            Paragraph::Checklist { items } => {
                let mut queue: std::collections::VecDeque<_> = items.into();
                while let Some(item) = queue.pop_front() {
                    let marker = if item.checked { "[x] " } else { "[ ] " };
                    let mut spans = vec![Span::new_text(marker)];
                    spans.extend(item.content);
                    push_line(spans);
                    for child in item.children.into_iter().rev() {
                        queue.push_front(child);
                    }
                }
            }
            Paragraph::DefinitionList { items } => {
                for item in items {
                    for term in item.terms {
                        push_line(term);
                    }
                    let mut spans = Vec::new();
                    flatten_paragraphs(item.definition, metadata, &mut spans);
                    push_line(spans);
                }
            }
            Paragraph::Table { rows } => {
                for row in rows {
                    let mut spans = Vec::new();
                    for cell in row.cells {
                        if !spans.is_empty() {
                            spans.push(Span::new_text(" | "));
                        }
                        spans.extend(cell.content);
                    }
                    push_line(spans);
                }
            }
            Paragraph::Footnote { label, children } => {
                let children = children_with_label(&label, &children);
                let mut spans = Vec::new();
                flatten_paragraphs(children, metadata, &mut spans);
                push_line(spans);
            }
            Paragraph::HorizontalRule => {}
        }
    }
}

fn is_block_macro(source: &str) -> bool {
    ["image::", "video::", "audio::"]
        .iter()
        .any(|name| source.starts_with(name))
}

fn convert_inlines(nodes: &[InlineNode<'_>]) -> Vec<Span> {
    let mut converter = InlineConverter::default();
    converter.convert(nodes);
    converter.finish()
}

/// Remembers the source of markup without an equivalent in the document model.
fn keep_source(span: Span, source: &str) -> Span {
    // An attribute could be defined anywhere in the document, and neither the
    // definition nor the place it applies to are part of the model.
    if source.contains('{') || source.contains('\n') {
        span
    } else {
        span.with_raw(SourceFormat::AsciiDoc, source)
    }
}

#[derive(Default)]
struct InlineConverter {
    spans: Vec<Span>,
    /// Set after a line break, which ends with a newline of its own.
    skip_newline: bool,
    /// Whether a newline in the source is one in the output.
    keep_line_breaks: bool,
}

impl InlineConverter {
    fn convert(&mut self, nodes: &[InlineNode<'_>]) {
        let mut nodes = nodes.iter().peekable();
        while let Some(node) = nodes.next() {
            // An entity in the value of an attribute, such as `{nbsp}`, comes in
            // two pieces.
            if let (InlineNode::Raw { value: start, .. }, Some(InlineNode::Text { value, .. })) =
                (node, nodes.peek())
            {
                if let Some((entity, rest)) = split_entity(start.as_ref(), value.as_ref()) {
                    self.push_text(&entity);
                    self.push_source_text(rest);
                    nodes.next();
                    continue;
                }
            }
            self.convert_node(node);
        }
    }

    fn finish(self) -> Vec<Span> {
        self.spans
    }

    fn convert_children(&mut self, nodes: &[InlineNode<'_>]) -> Vec<Span> {
        let mut converter = InlineConverter {
            spans: Vec::new(),
            skip_newline: std::mem::take(&mut self.skip_newline),
            keep_line_breaks: self.keep_line_breaks,
        };
        converter.convert(nodes);
        self.skip_newline = converter.skip_newline;
        converter.spans
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(last)
                if last.style == InlineStyle::None
                    && last.children.is_empty()
                    && last.raw.is_none() =>
            {
                last.text.push_str(text)
            }
            _ => self.spans.push(Span::new_text(text)),
        }
    }

    fn push_source_text(&mut self, text: &str) {
        let text = if std::mem::take(&mut self.skip_newline) {
            text.strip_prefix('\n').unwrap_or(text)
        } else {
            text
        };
        if self.keep_line_breaks || !text.contains('\n') {
            self.push_text(text);
            return;
        }
        // An empty line separates the paragraphs of a table cell.
        let paragraphs: Vec<_> = text
            .split("\n\n")
            .map(|paragraph| paragraph.replace('\n', " "))
            .collect();
        self.push_text(&paragraphs.join("\n"));
    }

    fn convert_node(&mut self, node: &InlineNode<'_>) {
        let source = node.span().data();
        match node {
            InlineNode::Text { value, .. } => self.push_source_text(value.as_ref()),
            InlineNode::CharRef { value, .. } => self.push_text(&char_ref_text(value)),
            InlineNode::Raw { value, form, .. } => match form {
                RawForm::AsIs => {
                    for span in html_to_spans(value.as_ref()) {
                        self.spans.push(span);
                    }
                }
                RawForm::Escaped => self.push_source_text(value.as_ref()),
            },
            InlineNode::Styled(styled) => self.convert_styled(styled, source),
            InlineNode::Ref(reference) => self.convert_ref(reference),
            InlineNode::Image(image) => {
                let alt = image.alt.as_ref().map(|alt| alt.as_ref()).unwrap_or("");
                let span = if image.is_icon {
                    Span::new_text(format!("[{alt}]"))
                } else {
                    let mut span = Span::new_styled(InlineStyle::Link)
                        .with_link_target(unescape_target(image.target.as_ref()));
                    if !alt.is_empty() {
                        span.children.push(Span::new_text(alt));
                    }
                    span
                };
                self.spans.push(keep_source(span, source));
            }
            InlineNode::Footnote(footnote) => self.convert_footnote(footnote, source),
            InlineNode::Anchor(anchor) => {
                // The label of an entry in a bibliography comes after this, as text.
                let source = if anchor.is_bibliography {
                    format!("[[{}]]", anchor.id.as_ref())
                } else {
                    source.to_string()
                };
                self.push_unless_empty(keep_source(Span::new_text(""), &source));
            }
            InlineNode::Ui(ui) => {
                let text = match &ui.kind {
                    UiKind::Keyboard(keys) => join(keys.iter().map(|key| key.as_ref()), "+"),
                    UiKind::Button(label) => format!("[{}]", label.as_ref()),
                    UiKind::Menu {
                        menu,
                        submenus,
                        item,
                        ..
                    } => join(
                        std::iter::once(menu)
                            .chain(submenus)
                            .chain(item)
                            .map(|entry| entry.as_ref()),
                        " › ",
                    ),
                    _ => source.to_string(),
                };
                self.spans.push(keep_source(Span::new_text(text), source));
            }
            InlineNode::IndexTerm(term) => {
                let mut span = Span::new_text("");
                if term.visible {
                    span.children = self.convert_children(&term.children);
                }
                self.push_unless_empty(keep_source(span, source));
            }
            InlineNode::Callout(callout) => {
                self.push_text(&format!("<{}>", callout.number.as_ref()));
            }
            InlineNode::Stem(stem) => {
                let span = Span::new_text(stem.value.as_ref());
                self.spans.push(keep_source(span, source));
            }
            InlineNode::LineBreak { .. } => {
                self.push_text("\n");
                self.skip_newline = true;
            }
            // `InlineNode` can grow. Better show the markup than nothing.
            _ => self.push_source_text(source),
        }
    }

    fn push_unless_empty(&mut self, span: Span) {
        if span.has_content() || span.raw.is_some() {
            self.spans.push(span);
        }
    }

    fn convert_styled(&mut self, styled: &Styled<'_>, source: &str) {
        let children = self.convert_children(&styled.children);
        let has_role = |name: &str| styled.roles.iter().any(|role| role.as_ref() == name);
        let style = match styled.variant {
            StyleVariant::Strong => InlineStyle::Bold,
            StyleVariant::Emphasis => InlineStyle::Italic,
            StyleVariant::Code => InlineStyle::Code,
            StyleVariant::Mark => InlineStyle::Highlight,
            StyleVariant::Unquoted if has_role("underline") => InlineStyle::Underline,
            StyleVariant::Unquoted if has_role("line-through") => InlineStyle::Strike,
            StyleVariant::Superscript | StyleVariant::Subscript => {
                let span = Span::new_text("").with_children(children);
                self.push_unless_empty(keep_source(span, source));
                return;
            }
            StyleVariant::DoubleQuote | StyleVariant::SingleQuote => {
                let is_double = styled.variant == StyleVariant::DoubleQuote;
                let (open, close) = if is_double {
                    ("“", "”")
                } else {
                    ("‘", "’")
                };
                self.push_text(open);
                self.push_all(children);
                self.push_text(close);
                return;
            }
            _ => {
                self.push_all(children);
                return;
            }
        };
        if !children.is_empty() {
            self.spans
                .push(Span::new_styled(style).with_children(children));
        }
    }

    /// Adds spans that might continue the text before them.
    fn push_all(&mut self, spans: Vec<Span>) {
        for span in spans {
            if span.style == InlineStyle::None && span.children.is_empty() && span.raw.is_none() {
                self.push_text(&span.text);
            } else {
                self.spans.push(span);
            }
        }
    }

    fn convert_ref(&mut self, reference: &Ref<'_>) {
        let target = &unescape_target(reference.target.as_ref());
        let mut children = self.convert_children(&reference.children);
        let link_target = if reference.variant == RefVariant::Xref {
            let resolved = reference.resolved.as_ref();
            let derived = reference.derived.as_ref();
            if children.is_empty() {
                let text = resolved
                    .and_then(|resolved| resolved.text.as_deref())
                    .or(derived.map(|derived| derived.text.as_str()));
                children = match text {
                    Some(text) => html_to_spans(text),
                    None => vec![Span::new_text(format!("[{target}]"))],
                };
            }
            match (resolved, derived) {
                (Some(resolved), _) => resolved.href.clone(),
                // What this holds is the name of the HTML file, but it's the
                // source that is known to exist.
                (None, Some(_)) if !target.is_empty() => target.to_string(),
                _ => format!("#{target}"),
            }
        } else {
            target.to_string()
        };
        let mut span = Span::new_styled(InlineStyle::Link)
            .with_link_target(link_target)
            .with_children(children);
        span.strip_redundant_link_description();
        self.spans.push(span);
    }

    fn convert_footnote(&mut self, footnote: &Footnote<'_>, source: &str) {
        let children = self.convert_children(&footnote.children);
        if footnote.number.is_none() || (footnote.is_reference && footnote.id.is_none()) {
            // There is no such footnote.
            let span = Span::new_text("").with_children(vec![Span::new_text("[?]")]);
            self.spans.push(keep_source(span, source));
            return;
        }
        let id = footnote.id.as_ref().map(|id| id.as_ref());
        let mut span = Span::new_footnote("").with_children(children);
        span.link_target = id.map(str::to_string);
        if !footnote.is_reference && span.children.is_empty() {
            span.children.push(Span::new_text(""));
        }
        self.spans.push(span);
    }
}

fn join<'a>(parts: impl Iterator<Item = &'a str>, separator: &str) -> String {
    parts.collect::<Vec<_>>().join(separator)
}

/// The parser returns targets the way they have to be written in HTML.
fn unescape_target(target: &str) -> String {
    target
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn split_entity<'a>(start: &str, text: &'a str) -> Option<(String, &'a str)> {
    if start != "&" {
        return None;
    }
    let (name, rest) = text.split_once(';')?;
    let source = format!("&{name};");
    let entity = html_escape::decode_html_entities(&source);
    (entity != source).then(|| (entity.into_owned(), rest))
}

fn char_ref_text(value: &CharRef<'_>) -> String {
    match value {
        CharRef::Special(ch) => ch.to_string(),
        // Dashes come with thin spaces around them, or with zero-width ones to
        // allow for a line break.
        CharRef::Replacement(text) => text.replace('\u{2009}', " ").replace('\u{200b}', ""),
        CharRef::Entity(entity) => html_escape::decode_html_entities(entity.as_ref()).into_owned(),
        _ => String::new(),
    }
}

/// Converts the HTML of a passthrough.
fn html_to_spans(source: &str) -> Vec<Span> {
    if source.contains('<') {
        if let Ok(document) = html::parse(source.as_bytes()) {
            let mut spans = Vec::new();
            flatten_paragraphs(document.paragraphs, None, &mut spans);
            return spans;
        }
    }
    if source.is_empty() {
        return Vec::new();
    }
    vec![Span::new_text(html_escape::decode_html_entities(source))]
}

/// Collects the text exactly as it was written, including line breaks.
fn collect_text(nodes: &[InlineNode<'_>]) -> String {
    let mut text = String::new();
    for node in nodes {
        match node {
            InlineNode::Text { value, .. } | InlineNode::Raw { value, .. } => {
                text.push_str(value.as_ref())
            }
            InlineNode::CharRef { value, .. } => text.push_str(&char_ref_text(value)),
            InlineNode::Styled(styled) => text.push_str(&collect_text(&styled.children)),
            InlineNode::Ref(reference) if reference.children.is_empty() => {
                text.push_str(reference.target.as_ref())
            }
            InlineNode::Ref(reference) => text.push_str(&collect_text(&reference.children)),
            InlineNode::Callout(callout) => {
                let number = callout.number.as_ref();
                match &callout.guard {
                    CalloutGuard::LineComment(prefix) => {
                        text.push_str(prefix.as_ref());
                        text.push_str(&format!("<{number}>"));
                    }
                    CalloutGuard::Xml => text.push_str(&format!("<!--{number}-->")),
                    _ => text.push_str(&format!("<{number}>")),
                }
            }
            InlineNode::LineBreak { .. } => {}
            other => text.push_str(other.span().data()),
        }
    }
    text
}
