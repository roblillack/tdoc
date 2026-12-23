//! Convert between Markdown text and FTML [`Document`](crate::Document) trees.

use crate::inline::merge_adjacent_spans;
use crate::metadata;
use crate::source::{self, Inner, SourceBlock, SourceDocument, SourceItem};
use crate::{
    AlertKind, Alignment, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph,
    ParagraphType, SourceFormat, Span, TableCell, TableRow,
};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::borrow::Cow;
use std::io::{Read, Write};
use std::ops::Range;

mod splice;
use splice::MarkdownSyntax;

/// Parses Markdown into a [`Document`], including YAML metadata (frontmatter) if present.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::{markdown, ParagraphType};
///
/// let doc = markdown::parse(Cursor::new("# Heading")).unwrap();
/// assert_eq!(doc.paragraphs[0].paragraph_type(), ParagraphType::Header1);
/// ```
///
/// With metadata (frontmatter):
///
/// ```
/// use std::io::Cursor;
/// use tdoc::markdown;
///
/// let input = "---\ntitle: Hello\n---\n\n# Heading";
/// let doc = markdown::parse(Cursor::new(input)).unwrap();
/// assert!(doc.metadata.is_some());
/// let meta = doc.metadata.as_ref().unwrap();
/// assert_eq!(meta.get("title").unwrap().as_str(), Some("Hello"));
/// ```
pub fn parse<R: Read>(mut reader: R) -> crate::Result<Document> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;

    // Extract metadata (frontmatter) if present
    let (metadata, content) = metadata::extract(&input)?;

    let (mut doc, _) = build_document(content);
    doc.metadata = metadata;
    Ok(doc)
}

/// Like [`parse`], but keeps the source text and remembers which part of it each
/// paragraph came from. Pass the result to [`write_spliced`] to save an edited
/// copy of the document without changing anything that wasn't edited.
pub fn parse_with_source<R: Read>(mut reader: R) -> crate::Result<SourceDocument> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;

    let (metadata, content) = metadata::extract(&input)?;
    let content_start = input.len() - content.len();
    let (mut doc, mut blocks) = build_document(content);
    doc.metadata = metadata;
    for block in &mut blocks {
        block.shift(content_start);
    }
    Ok(SourceDocument::new(input, content_start, doc, blocks))
}

/// Parses Markdown into a [`Document`] without processing metadata.
///
/// Use this if you want to parse metadata separately or don't expect
/// metadata (frontmatter) in the input.
pub fn parse_without_metadata<R: Read>(mut reader: R) -> crate::Result<Document> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;

    Ok(build_document(&input).0)
}

fn parser_options() -> Options {
    Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_WIKILINKS
        | Options::ENABLE_TABLES
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_FOOTNOTES
}

/// Drives the [`MarkdownBuilder`] over `content`, reconstructing empty
/// paragraphs from runs of blank lines between top-level blocks.
///
/// `pulldown-cmark` collapses any run of blank lines into a single paragraph
/// separator and emits no event for the blank lines themselves, so an empty
/// paragraph the author left between two blocks would otherwise be lost. We use
/// the offset iterator to measure the source gap between consecutive top-level
/// blocks and re-insert one empty [`Paragraph::Text`] per extra blank-line
/// pair. This mirrors [`write`], which serializes empty paragraphs as blank
/// lines, so documents round-trip.
///
/// Also returns which part of `content` the top-level paragraphs came from.
fn build_document(content: &str) -> (Document, Vec<SourceBlock>) {
    let mut builder = MarkdownBuilder::new();
    let mut tracker = SourceTracker::new(content);
    for (event, range) in Parser::new_ext(content, parser_options()).into_offset_iter() {
        tracker.handle_event(&mut builder, event, range);
    }
    let blocks = tracker.finish();
    (builder.finish(), blocks)
}

/// Passes events on to a [`MarkdownBuilder`] and keeps track of which part of
/// the source the paragraphs it builds come from.
struct SourceTracker<'a> {
    content: &'a str,
    /// The document, and the quotes, lists and list items that are open in it.
    frames: Vec<Frame>,
    /// Number of open pulldown-cmark tags that are not in `frames`.
    opaque: usize,
    /// End offset (into `content`) of the source text covered so far. This marks
    /// where the previous block's content stops so we can count the blank lines
    /// that follow it.
    content_end: usize,
}

struct Frame {
    /// Index of the container in the stack of the builder.
    context: usize,
    start: usize,
    /// Number of paragraphs that have been assigned to a block.
    paragraphs: usize,
    /// Start of the current block.
    block_start: Option<usize>,
    blocks: Vec<SourceBlock>,
    /// The items, if this is a list.
    items: Vec<SourceItem>,
    checkbox: Option<Range<usize>>,
    /// Whether the content can't be taken apart.
    opaque: bool,
}

impl Frame {
    fn new(context: usize, start: usize) -> Self {
        Self {
            context,
            start,
            paragraphs: 0,
            block_start: None,
            blocks: Vec::new(),
            items: Vec::new(),
            checkbox: None,
            opaque: false,
        }
    }
}

impl<'a> SourceTracker<'a> {
    fn new(content: &'a str) -> Self {
        Self {
            content,
            frames: vec![Frame::new(0, 0)],
            opaque: 0,
            content_end: 0,
        }
    }

    fn finish(mut self) -> Vec<SourceBlock> {
        std::mem::take(&mut self.frames[0].blocks)
    }

    fn handle_event(&mut self, builder: &mut MarkdownBuilder, event: Event, range: Range<usize>) {
        if self.opaque == 0 {
            match &event {
                Event::Start(Tag::Item) => {
                    let indentation = leading_whitespace(&self.content[range.clone()]);
                    let start = range.start + indentation;
                    self.cover(&event, start..range.end);
                    builder.handle_event(event, self.content, range.clone());
                    self.frames.push(Frame::new(builder.stack.len() - 1, start));
                    return;
                }
                Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::FootnoteDefinition(_)) => {
                    self.start_block(builder, &event, range.start);
                    builder.handle_event(event, self.content, range.clone());
                    let start = range.start;
                    self.frames.push(Frame::new(builder.stack.len() - 1, start));
                    return;
                }
                Event::End(
                    TagEnd::Item
                    | TagEnd::BlockQuote(_)
                    | TagEnd::List(_)
                    | TagEnd::FootnoteDefinition,
                ) => {
                    self.end_container(builder, event, range);
                    return;
                }
                Event::End(_) => {}
                _ => self.start_block(builder, &event, range.start),
            }
        }

        self.cover(&event, range.clone());
        if let (Event::TaskListMarker(_), 0 | 1) = (&event, self.opaque) {
            let frame = self.frame();
            if frame.blocks.is_empty() {
                frame.checkbox = Some(range.clone());
            }
        }
        match &event {
            Event::Start(_) => self.opaque += 1,
            Event::End(_) => self.opaque -= 1,
            _ => {}
        }
        builder.handle_event(event, self.content, range.clone());
        if let (Some(start), 1) = (builder.alert_text.take(), self.opaque) {
            self.frame().block_start = Some(start);
        }
        if self.opaque == 0 {
            if self.frames.len() == 1 {
                // Raw HTML opens a paragraph that nothing else closes.
                builder.close_open_paragraphs();
            }
            self.end_block(builder, Inner::Opaque);
        }
    }

    fn frame(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("the document is always open")
    }

    /// Notes that something starts that is, or is a part of, a block in the
    /// innermost container.
    fn start_block(&mut self, builder: &mut MarkdownBuilder, event: &Event, mut start: usize) {
        if matches!(
            event,
            Event::Rule
                | Event::Start(
                    Tag::Paragraph
                        | Tag::Heading { .. }
                        | Tag::CodeBlock(_)
                        | Tag::HtmlBlock
                        | Tag::FootnoteDefinition(_)
                        | Tag::BlockQuote(_)
                        | Tag::List(_)
                        | Tag::Table(_)
                        | Tag::DefinitionList
                )
        ) {
            // Every block ends the text of a tight list item, which has no tag.
            builder.close_open_paragraphs();
            self.end_block(builder, Inner::Opaque);
        }
        if self.frames.len() == 1 {
            // Leading blank lines have no preceding block to separate from, and
            // the writer does not preserve them.
            if self.content_end > 0 {
                for at in empty_paragraphs(self.content, self.content_end..start) {
                    builder.push_empty_paragraph();
                    self.frame().block_start = Some(at);
                    self.push_block(builder, at, Inner::Opaque);
                }
            }
        } else if matches!(event, Event::Start(Tag::CodeBlock(CodeBlockKind::Indented))) {
            // The indentation that makes it code belongs to the block, but is
            // not a part of the range. In a footnote, that of the first block tells
            // nothing about the others.
            let context = self.frame().context;
            let in_footnote = matches!(
                builder.stack.get(context),
                Some(BlockContext::Footnote { .. })
            );
            match self.unindented(start) {
                Some(line) if !in_footnote => start = line,
                _ => self.frame().opaque = true,
            }
        }
        self.frame().block_start.get_or_insert(start);
    }

    /// Where the line of an indented block at `position` would start if it had the
    /// same indentation as the first block of its container.
    fn unindented(&mut self, position: usize) -> Option<usize> {
        let content = self.content;
        let first = self.frame().blocks.first()?.range.start;
        let line_start = content[..position].rfind('\n').map_or(0, |at| at + 1);
        let start = line_start + source::line_prefix(content, first).len();
        let indentation = content.get(start..position)?;
        (!content[line_start..start].contains('\t') && indentation.trim().is_empty())
            .then_some(start)
    }

    /// Creates a block if the builder has added paragraphs to the innermost
    /// container.
    fn end_block(&mut self, builder: &MarkdownBuilder, inner: Inner) {
        let end = self.content_end;
        let frame = self.frame();
        if builder.paragraph_count(frame.context) > frame.paragraphs {
            self.push_block(builder, end, inner);
        } else if builder.stack.len() == frame.context + 1 {
            // This was something without a representation, such as a comment.
            frame.block_start = None;
        }
    }

    fn push_block(&mut self, builder: &MarkdownBuilder, end: usize, inner: Inner) {
        let content = self.content;
        let is_document = self.frames.len() == 1;
        let frame = self.frame();
        let mut start = frame.block_start.take().unwrap_or(end);
        if is_document {
            start = block_start(content, start);
        }
        let paragraphs = frame.paragraphs..builder.paragraph_count(frame.context);
        frame.paragraphs = paragraphs.end;
        frame.blocks.push(SourceBlock {
            range: start..end.max(start),
            content: start..end.max(start),
            inner: if paragraphs.len() == 1 {
                inner
            } else {
                Inner::Opaque
            },
            paragraphs,
        });
    }

    fn end_container(&mut self, builder: &mut MarkdownBuilder, event: Event, range: Range<usize>) {
        builder.close_open_paragraphs();
        if !matches!(event, Event::End(TagEnd::List(_))) {
            self.end_block(builder, Inner::Opaque);
        }
        self.cover(&event, range.clone());
        let is_item = matches!(event, Event::End(TagEnd::Item));
        let is_list = matches!(event, Event::End(TagEnd::List(_)));
        builder.handle_event(event, self.content, range.clone());

        let end = self.content_end;
        let Some(mut frame) = self.frames.pop() else {
            return;
        };
        if frame.opaque {
            frame.blocks.clear();
        }
        if is_item {
            self.frame().items.push(SourceItem {
                range: frame.start..end.max(frame.start),
                content: frame.start..end.max(frame.start),
                checkbox: frame.checkbox,
                blocks: frame.blocks,
            });
        } else if is_list {
            self.end_block(builder, Inner::Items(frame.items));
        } else {
            self.end_block(builder, Inner::Blocks(frame.blocks));
        }
    }

    /// Moves the end of the covered source text.
    fn cover(&mut self, event: &Event, range: Range<usize>) {
        let source = &self.content[range.clone()];
        let covered = match event {
            // A list can end in an item that holds nothing but its marker.
            Event::Start(Tag::Item) => source.find(char::is_whitespace).unwrap_or(source.len()),
            Event::Start(_) => 0,
            // The range of a list can include what follows it, such as link
            // reference definitions, or the block below a definition list.
            Event::End(
                TagEnd::List(_)
                | TagEnd::Item
                | TagEnd::DefinitionList
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition,
            ) => 0,
            Event::End(TagEnd::Link | TagEnd::Image) => link_source(self.content, &range).len(),
            // Other end events count as well: a block may hold nothing that
            // emits a content event, such as an image without alt text. Ranges
            // can reach into the blank lines that follow, which are not content.
            _ => source.trim_end().len(),
        };
        self.content_end = self.content_end.max(range.start + covered);
    }
}

/// The source of a link or an image. The range of a collapsed reference lacks the
/// empty brackets at its end.
fn link_source<'a>(content: &'a str, range: &Range<usize>) -> &'a str {
    let source = &content[range.clone()];
    if source.ends_with(']') && content[range.end..].starts_with("[]") {
        &content[range.start..range.end + 2]
    } else {
        source
    }
}

fn leading_whitespace(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// Where a top-level block starts, including the indentation of its first line.
fn block_start(content: &str, start: usize) -> usize {
    let indentation = content[..start]
        .bytes()
        .rev()
        .take_while(|byte| matches!(byte, b' ' | b'\t'));
    start - indentation.count()
}

/// Finds the empty paragraphs in the source text between two top-level blocks,
/// and returns where each of them is.
fn empty_paragraphs(content: &str, gap: Range<usize>) -> Vec<usize> {
    // Splitting the gap yields the tail of the previous block's line first and
    // the head of the next block's line last; neither is an inter-block line, so
    // both are dropped.
    let mut lines = Vec::new();
    let mut line_start = gap.start;
    for line in content[gap].split('\n') {
        lines.push((line_start, line));
        line_start += line.len() + 1;
    }
    let lines = lines
        .get(1..lines.len().saturating_sub(1))
        .unwrap_or_default();
    // Canonical spacing between two blocks is a single blank line. Every
    // additional pair of blank lines is one empty paragraph the author left
    // between the blocks. Odd counts are normalized down. Non-blank source lines
    // that `pulldown-cmark` consumes without emitting an event, most notably
    // link reference definitions, separate runs of blank lines that are measured
    // one by one, so that they don't add up to an empty paragraph.
    lines
        .split(|(_, line)| !line.trim().is_empty())
        .flat_map(|run| {
            run.iter()
                .skip(1)
                .step_by(2)
                .take(run.len().saturating_sub(1) / 2)
        })
        .map(|(start, _)| *start)
        .collect()
}

struct MarkdownBuilder {
    stack: Vec<BlockContext>,
    in_html_comment: bool,
    /// The source of the raw HTML block that is open.
    html_block: Option<String>,
    /// Everything up to this offset has been dealt with already.
    skip_until: usize,
    /// Where the text starts that is in the same paragraph as the first line of an
    /// alert, if that's what the last event was about.
    alert_text: Option<usize>,
}

impl MarkdownBuilder {
    fn new() -> Self {
        Self {
            stack: vec![BlockContext::Document {
                paragraphs: Vec::new(),
            }],
            in_html_comment: false,
            html_block: None,
            skip_until: 0,
            alert_text: None,
        }
    }

    fn finish(mut self) -> Document {
        self.close_open_paragraphs();
        if self.stack.len() != 1 {
            // Best effort: collapse any remaining containers
            while self.stack.len() > 1 {
                match self.stack.pop() {
                    Some(BlockContext::Paragraph(ctx)) => {
                        let paragraph = ctx.finish();
                        self.add_paragraph_to_parent(paragraph);
                    }
                    Some(BlockContext::List {
                        ordered,
                        runs,
                        footnotes,
                    }) => {
                        for paragraph in Self::finish_list(ordered, runs)
                            .into_iter()
                            .chain(footnotes)
                        {
                            self.add_paragraph_to_parent(paragraph);
                        }
                    }
                    Some(BlockContext::ListItem {
                        paragraphs,
                        checklist_state,
                    }) => {
                        if let Some(BlockContext::List {
                            runs, footnotes, ..
                        }) = self.stack.last_mut()
                        {
                            Self::add_item_to_list(runs, footnotes, paragraphs, checklist_state);
                        }
                    }
                    Some(BlockContext::Quote { alert, children }) => {
                        let paragraph = Paragraph::quote_or_alert(alert, children);
                        self.add_paragraph_to_parent(paragraph);
                    }
                    Some(BlockContext::Footnote { label, children }) => {
                        self.add_paragraph_to_parent(Paragraph::Footnote { label, children });
                    }
                    Some(BlockContext::Table {
                        rows, alignments, ..
                    }) => {
                        let paragraph = build_table(rows, &alignments);
                        self.add_paragraph_to_parent(paragraph);
                    }
                    Some(BlockContext::TableRow { cells }) => {
                        if let Some(BlockContext::Table { rows, .. }) = self.stack.last_mut() {
                            if !cells.is_empty() {
                                rows.push(TableRow { cells });
                            }
                        }
                    }
                    Some(BlockContext::TableCell { is_header, context }) => {
                        let paragraph = context.finish();
                        let content = match paragraph {
                            Paragraph::Text { content } => content,
                            _ => Vec::new(),
                        };
                        let cell = TableCell::new(is_header).with_content(content);
                        if let Some(BlockContext::TableRow { cells }) = self.stack.last_mut() {
                            cells.push(cell);
                        }
                    }
                    Some(BlockContext::DefinitionTitle { context }) => {
                        let paragraph = context.finish();
                        let term = match paragraph {
                            Paragraph::Text { content } => content,
                            _ => Vec::new(),
                        };
                        if let Some(BlockContext::DefinitionList { items }) = self.stack.last_mut()
                        {
                            add_definition_term(items, term);
                        }
                    }
                    Some(BlockContext::DefinitionDefinition { paragraphs }) => {
                        if let Some(BlockContext::DefinitionList { items }) = self.stack.last_mut()
                        {
                            add_definition_description(items, paragraphs);
                        }
                    }
                    Some(BlockContext::DefinitionList { items }) => {
                        let paragraph =
                            Paragraph::new_definition_list().with_definition_items(items);
                        self.add_paragraph_to_parent(paragraph);
                    }
                    Some(BlockContext::Document { paragraphs }) => {
                        return Document {
                            metadata: None,
                            paragraphs,
                        };
                    }
                    None => break,
                }
            }
        }

        match self.stack.pop() {
            Some(BlockContext::Document { paragraphs }) => Document {
                metadata: None,
                paragraphs,
            },
            _ => Document::new(),
        }
    }

    /// Handles an event that stands for the given range of `content`.
    fn handle_event(&mut self, event: Event<'_>, content: &str, range: Range<usize>) {
        // The end of a block has the range of all of it, so only what is inside of
        // a paragraph can be skipped.
        let ends_block = matches!(&event, Event::End(tag) if !matches!(
            tag,
            TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Superscript
                | TagEnd::Subscript
                | TagEnd::Link
                | TagEnd::Image
        ));
        if range.start < self.skip_until && !ends_block {
            return;
        }
        match event {
            Event::Start(tag) => {
                let is_paragraph = matches!(tag, Tag::Paragraph);
                self.handle_start_tag(tag);
                if is_paragraph {
                    self.read_alert_marker(content, range);
                }
            }
            Event::End(TagEnd::Image) => {
                let source = self.inline_source(link_source(content, &range));
                if let Some(image) = self
                    .inline_context()
                    .and_then(|context| context.inline_stack.last_mut())
                {
                    image.raw = Span::new_text("")
                        .with_raw(SourceFormat::Markdown, source)
                        .raw;
                }
                self.handle_end_tag(TagEnd::Image);
            }
            Event::End(tag_end) => self.handle_end_tag(tag_end),
            Event::Text(text) => self.handle_text(text.as_ref()),
            Event::Html(html) => {
                if let Some(source) = &mut self.html_block {
                    source.push_str(&html.replace('\r', ""));
                }
                self.handle_html(html.as_ref(), None);
            }
            Event::InlineHtml(html) => {
                let source = self.inline_source(&html);
                self.handle_html(html.as_ref(), Some(source));
            }
            Event::Code(text) => self.push_code(text.as_ref()),
            Event::FootnoteReference(reference) => {
                let span = Span::new_footnote(reference.into_string());
                self.ensure_paragraph().push_span(span);
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.push_text(math.as_ref());
            }
            Event::SoftBreak => self.push_soft_break(),
            Event::HardBreak => self.push_hard_break(),
            Event::Rule => self.push_thematic_break(),
            Event::TaskListMarker(checked) => self.push_task_marker(checked),
        }
    }

    /// Adds a span that looks like its own source.
    fn push_raw(&mut self, source: &str) {
        let span = Span::new_text(source).with_raw(SourceFormat::Markdown, source);
        self.ensure_paragraph().push_span(span);
    }

    /// The source of an inline element on a single line, without what belongs to
    /// the containers it is in.
    fn inline_source(&self, source: &str) -> String {
        let in_quote = self
            .stack
            .iter()
            .any(|context| matches!(context, BlockContext::Quote { .. }));
        source
            .lines()
            .enumerate()
            .map(|(index, line)| match index {
                0 => line,
                _ => line
                    .trim_start_matches(|ch: char| ch.is_whitespace() || (in_quote && ch == '>')),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Reads the first line of an alert (`> [!NOTE]`). Some programs have more to it,
    /// such as a title, which has to stay on a line of its own.
    fn read_alert_marker(&mut self, content: &str, range: Range<usize>) {
        let is_first_in_quote = matches!(
            self.stack.as_slice(),
            [.., BlockContext::Quote { children, .. }, BlockContext::Paragraph(_)]
                if children.is_empty()
        );
        let source = &content[range.clone()];
        let line = source.lines().next().unwrap_or_default();
        let is_marker = line.strip_prefix("[!").is_some_and(|rest| {
            let name = rest.trim_start_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '-');
            name.len() < rest.len() && name.starts_with(']')
        });
        if !is_first_in_quote || !is_marker {
            return;
        }
        let line = line.trim_end();
        let has_text = source.trim_end().len() > line.len();
        let name = line
            .strip_prefix("[!")
            .and_then(|name| name.strip_suffix(']'));
        if let Some(kind) = name.and_then(AlertKind::from_name) {
            let parent = self.stack.len() - 2;
            if let BlockContext::Quote { alert, .. } = &mut self.stack[parent] {
                *alert = Some(kind);
            }
            self.skip_until = range.end;
            if has_text {
                let text = &source[line.len()..];
                let text = text.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '>');
                self.skip_until = range.start + source.len() - text.len();
                self.alert_text = Some(self.skip_until);
            }
            return;
        }
        let (display, raw) = if has_text {
            (format!("{line} "), format!("{line}\n"))
        } else {
            (line.to_string(), line.to_string())
        };
        self.ensure_paragraph()
            .push_span(Span::new_text(display).with_raw(SourceFormat::Markdown, raw));
        self.skip_until = range.start + source.find('\n').unwrap_or(source.len());
        if has_text {
            // Including the line break.
            self.skip_until += 1;
        }
    }

    fn handle_start_tag(&mut self, tag: Tag<'_>) {
        if matches!(
            tag,
            Tag::Paragraph | Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::HtmlBlock
        ) {
            // The text of a tight list item is not enclosed in tags, and neither
            // is raw HTML. Both end where another block starts.
            self.close_open_paragraphs();
        }
        match tag {
            Tag::Paragraph => {
                self.start_paragraph(ParagraphType::Text);
            }
            Tag::Heading { level, .. } => {
                let paragraph_type = match level {
                    HeadingLevel::H1 => ParagraphType::Header1,
                    HeadingLevel::H2 => ParagraphType::Header2,
                    HeadingLevel::H3 => ParagraphType::Header3,
                    HeadingLevel::H4 => ParagraphType::Header4,
                    HeadingLevel::H5 => ParagraphType::Header5,
                    HeadingLevel::H6 => ParagraphType::Header6,
                };
                self.start_paragraph(paragraph_type);
            }
            Tag::BlockQuote(_) => {
                self.close_open_paragraphs();
                self.stack.push(BlockContext::Quote {
                    alert: None,
                    children: Vec::new(),
                });
            }
            Tag::List(start) => {
                self.close_open_paragraphs();
                let ordered = start.is_some();
                self.stack.push(BlockContext::List {
                    ordered,
                    runs: Vec::new(),
                    footnotes: Vec::new(),
                });
            }
            Tag::Item => {
                self.stack.push(BlockContext::ListItem {
                    paragraphs: Vec::new(),
                    checklist_state: None,
                });
            }
            Tag::Emphasis => {
                self.ensure_paragraph()
                    .start_inline(Span::new_styled(InlineStyle::Italic));
            }
            Tag::Strong => {
                self.ensure_paragraph()
                    .start_inline(Span::new_styled(InlineStyle::Bold));
            }
            Tag::Strikethrough => {
                self.ensure_paragraph()
                    .start_inline(Span::new_styled(InlineStyle::Strike));
            }
            Tag::Link { dest_url, .. } => {
                let span =
                    Span::new_styled(InlineStyle::Link).with_link_target(dest_url.into_string());
                self.ensure_paragraph().start_inline(span);
            }
            Tag::Image { dest_url, .. } => {
                let span =
                    Span::new_styled(InlineStyle::Link).with_link_target(dest_url.into_string());
                self.ensure_paragraph().start_inline(span);
            }
            Tag::CodeBlock(kind) => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) if !info.trim().is_empty() => {
                        Some(info.trim().to_string())
                    }
                    _ => None,
                };
                self.start_paragraph(ParagraphType::CodeBlock).language = language;
            }
            Tag::FootnoteDefinition(name) => {
                self.close_open_paragraphs();
                self.stack.push(BlockContext::Footnote {
                    label: name.into_string(),
                    children: Vec::new(),
                });
            }
            Tag::Table(alignments) => {
                self.close_open_paragraphs();
                self.stack.push(BlockContext::Table {
                    rows: Vec::new(),
                    in_head: false,
                    alignments: alignments.into_iter().map(alignment_of).collect(),
                });
            }
            Tag::TableHead => {
                if let Some(BlockContext::Table { in_head, .. }) = self.stack.last_mut() {
                    *in_head = true;
                }
                self.stack
                    .push(BlockContext::TableRow { cells: Vec::new() });
            }
            Tag::TableRow => {
                self.stack
                    .push(BlockContext::TableRow { cells: Vec::new() });
            }
            Tag::TableCell => {
                let is_header = self.current_table_in_head();
                self.stack.push(BlockContext::TableCell {
                    is_header,
                    context: ParagraphContext::new(ParagraphType::Text),
                });
            }
            Tag::DefinitionList => {
                self.close_open_paragraphs();
                self.stack
                    .push(BlockContext::DefinitionList { items: Vec::new() });
            }
            Tag::DefinitionListTitle => {
                self.stack.push(BlockContext::DefinitionTitle {
                    context: ParagraphContext::new(ParagraphType::Text),
                });
            }
            Tag::DefinitionListDefinition => {
                self.stack.push(BlockContext::DefinitionDefinition {
                    paragraphs: Vec::new(),
                });
            }
            Tag::HtmlBlock => {
                self.html_block = Some(String::new());
                self.start_paragraph(ParagraphType::Text);
            }
            Tag::Superscript | Tag::Subscript | Tag::MetadataBlock(_) => {
                // Currently unsupported tags.
            }
        }
    }

    fn handle_end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => {
                self.finish_paragraph();
            }
            TagEnd::BlockQuote(_) => {
                self.close_open_paragraphs();
                if let Some(BlockContext::Quote { alert, children }) = self.stack.pop() {
                    let paragraph = Paragraph::quote_or_alert(alert, children);
                    self.add_paragraph_to_parent(paragraph);
                }
            }
            TagEnd::List(_) => {
                self.close_open_paragraphs();
                if let Some(BlockContext::List {
                    ordered,
                    runs,
                    footnotes,
                }) = self.stack.pop()
                {
                    for paragraph in Self::finish_list(ordered, runs)
                        .into_iter()
                        .chain(footnotes)
                    {
                        self.add_paragraph_to_parent(paragraph);
                    }
                }
            }
            TagEnd::Item => {
                self.close_open_paragraphs();
                if let Some(BlockContext::ListItem {
                    paragraphs,
                    checklist_state,
                }) = self.stack.pop()
                {
                    if let Some(BlockContext::List {
                        runs, footnotes, ..
                    }) = self.stack.last_mut()
                    {
                        Self::add_item_to_list(runs, footnotes, paragraphs, checklist_state);
                    }
                }
            }
            TagEnd::Emphasis => {
                self.current_paragraph_inline_end(InlineStyle::Italic);
            }
            TagEnd::Strong => {
                self.current_paragraph_inline_end(InlineStyle::Bold);
            }
            TagEnd::Strikethrough => {
                self.current_paragraph_inline_end(InlineStyle::Strike);
            }
            TagEnd::Link | TagEnd::Image => {
                self.current_paragraph_inline_end(InlineStyle::Link);
            }
            TagEnd::CodeBlock => {
                self.finish_paragraph();
            }
            TagEnd::FootnoteDefinition => {
                self.close_open_paragraphs();
                if let Some(BlockContext::Footnote { label, children }) = self.stack.pop() {
                    self.add_paragraph_to_parent(Paragraph::Footnote { label, children });
                }
            }
            TagEnd::TableCell => {
                if let Some(BlockContext::TableCell { is_header, context }) = self.stack.pop() {
                    let paragraph = context.finish();
                    let content = match paragraph {
                        Paragraph::Text { content } => content,
                        _ => Vec::new(),
                    };
                    let cell = TableCell::new(is_header).with_content(content);
                    if let Some(BlockContext::TableRow { cells }) = self.stack.last_mut() {
                        cells.push(cell);
                    }
                }
            }
            TagEnd::TableRow | TagEnd::TableHead => {
                if let Some(BlockContext::TableRow { cells }) = self.stack.pop() {
                    if !cells.is_empty() {
                        if let Some(BlockContext::Table { rows, in_head, .. }) =
                            self.stack.last_mut()
                        {
                            rows.push(TableRow { cells });
                            if matches!(tag, TagEnd::TableHead) {
                                *in_head = false;
                            }
                        }
                    }
                }
            }
            TagEnd::Table => {
                if let Some(BlockContext::Table {
                    rows, alignments, ..
                }) = self.stack.pop()
                {
                    let paragraph = build_table(rows, &alignments);
                    self.add_paragraph_to_parent(paragraph);
                }
            }
            TagEnd::DefinitionListTitle => {
                if let Some(BlockContext::DefinitionTitle { context }) = self.stack.pop() {
                    let paragraph = context.finish();
                    let term = match paragraph {
                        Paragraph::Text { content } => content,
                        _ => Vec::new(),
                    };
                    if let Some(BlockContext::DefinitionList { items }) = self.stack.last_mut() {
                        add_definition_term(items, term);
                    }
                }
            }
            TagEnd::DefinitionListDefinition => {
                self.close_open_paragraphs();
                if let Some(BlockContext::DefinitionDefinition { paragraphs }) = self.stack.pop() {
                    if let Some(BlockContext::DefinitionList { items }) = self.stack.last_mut() {
                        add_definition_description(items, paragraphs);
                    }
                }
            }
            TagEnd::DefinitionList => {
                self.close_open_paragraphs();
                if let Some(BlockContext::DefinitionList { items }) = self.stack.pop() {
                    let paragraph = Paragraph::new_definition_list().with_definition_items(items);
                    self.add_paragraph_to_parent(paragraph);
                }
            }
            TagEnd::HtmlBlock => {
                if let Some(source) = self.html_block.take() {
                    self.finish_html_block(source.trim_end());
                }
            }
            TagEnd::MetadataBlock(_) | TagEnd::Superscript | TagEnd::Subscript => {
                // Currently unsupported block types; ignore closures.
            }
        }
    }

    fn strip_html_comments<'a>(&mut self, html: &'a str) -> Option<Cow<'a, str>> {
        let mut remaining = html;
        let mut output: Option<String> = None;

        loop {
            if self.in_html_comment {
                if let Some(end_idx) = remaining.find("-->") {
                    remaining = &remaining[end_idx + 3..];
                    self.in_html_comment = false;
                } else {
                    return output.map(Cow::Owned);
                }
            }

            match remaining.find("<!--") {
                Some(start_idx) => {
                    let (before, rest) = remaining.split_at(start_idx);
                    if !before.is_empty() {
                        output.get_or_insert_with(String::new).push_str(before);
                    }

                    remaining = &rest[4..];
                    if let Some(end_idx) = remaining.find("-->") {
                        remaining = &remaining[end_idx + 3..];
                    } else {
                        self.in_html_comment = true;
                        return output.map(Cow::Owned);
                    }
                }
                None => {
                    if remaining.is_empty() {
                        return output.map(Cow::Owned);
                    }

                    if let Some(mut collected) = output {
                        collected.push_str(remaining);
                        return Some(Cow::Owned(collected));
                    } else {
                        return Some(Cow::Borrowed(remaining));
                    }
                }
            }
        }
    }

    fn handle_text(&mut self, text: &str) {
        let Some(text) = self.strip_html_comments(text) else {
            return;
        };

        if text.is_empty() {
            return;
        }

        self.push_text(text.as_ref());
    }

    /// Turns the lines of an HTML block that were read into a single span with the
    /// given source. Nothing remains of a block of comments.
    fn finish_html_block(&mut self, source: &str) {
        let Some(BlockContext::Paragraph(context)) = self.stack.pop() else {
            return;
        };
        let mut display = context.finish().content().to_vec();
        if display.is_empty() {
            return;
        }
        if let Some(last) = display.last_mut() {
            last.text.truncate(last.text.trim_end_matches('\n').len());
        }
        let span = Span::new_text("")
            .with_children(display)
            .with_raw(SourceFormat::Markdown, source);
        self.add_paragraph_to_parent(Paragraph::new_text().with_content(vec![span]));
    }

    /// Handles a tag, or a line of an HTML block. For the former, `source` is what
    /// to write if the document model has no equivalent for it.
    fn handle_html(&mut self, html: &str, source: Option<String>) {
        let html = self.strip_html_comments(html);
        let html = html.as_deref().unwrap_or_default();

        let trimmed = html.trim();
        if trimmed.is_empty() {
            if let Some(source) = source {
                // Comments don't show up in the document, but are still there.
                let comment = Span::new_text("").with_raw(SourceFormat::Markdown, source);
                self.ensure_paragraph().push_span(comment);
            }
            return;
        }

        let lowercase = trimmed.to_ascii_lowercase();

        if is_open_tag(&lowercase, "mark") {
            self.ensure_paragraph()
                .start_inline(Span::new_styled(InlineStyle::Highlight));
            return;
        }

        if is_close_tag(&lowercase, "mark") {
            self.current_paragraph_inline_end(InlineStyle::Highlight);
            return;
        }

        if is_open_tag(&lowercase, "u") {
            self.ensure_paragraph()
                .start_inline(Span::new_styled(InlineStyle::Underline));
            return;
        }

        if is_close_tag(&lowercase, "u") {
            self.current_paragraph_inline_end(InlineStyle::Underline);
            return;
        }

        if is_open_tag(&lowercase, "del") {
            self.ensure_paragraph()
                .start_inline(Span::new_styled(InlineStyle::Strike));
            return;
        }

        if is_close_tag(&lowercase, "del") {
            self.current_paragraph_inline_end(InlineStyle::Strike);
            return;
        }

        match source {
            Some(source) => self.push_raw(&source),
            None => self.push_text(html),
        }
    }

    fn current_paragraph_inline_end(&mut self, style: InlineStyle) {
        // Inline content accumulates in whichever context `ensure_paragraph`
        // targets, so a closing style must be routed to the same one — a table
        // cell or definition term as well as an ordinary paragraph. Otherwise a
        // style closed mid-content (e.g. `*a* b`) would never be popped and the
        // following text would leak inside it.
        if let Some(context) = self.inline_context() {
            context.end_inline(style);
        }
    }

    /// The context that inline content is added to, if there is one open.
    fn inline_context(&mut self) -> Option<&mut ParagraphContext> {
        match self.stack.last_mut() {
            Some(BlockContext::Paragraph(context))
            | Some(BlockContext::TableCell { context, .. })
            | Some(BlockContext::DefinitionTitle { context }) => Some(context),
            _ => None,
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let paragraph = self.ensure_paragraph();
        // In raw HTML and indented code, the parser leaves CRLF line breaks as is.
        if text.contains('\r') {
            paragraph.push_text(&text.replace('\r', ""));
        } else {
            paragraph.push_text(text);
        }
    }

    fn push_code(&mut self, text: &str) {
        let paragraph = self.ensure_paragraph();
        paragraph.push_code(text);
    }

    fn push_soft_break(&mut self) {
        let paragraph = self.ensure_paragraph();
        paragraph.push_soft_break();
    }

    fn push_hard_break(&mut self) {
        let paragraph = self.ensure_paragraph();
        paragraph.push_hard_break();
    }

    /// Record a `[ ]` / `[x]` marker on the item being read. The kind of the
    /// *list* is not decided here: it follows from the items themselves when
    /// each one closes (see [`Self::add_item_to_list`]).
    fn push_task_marker(&mut self, checked: bool) {
        if let Some(BlockContext::ListItem {
            checklist_state, ..
        }) = self
            .stack
            .iter_mut()
            .rev()
            .find(|ctx| matches!(ctx, BlockContext::ListItem { .. }))
        {
            *checklist_state = Some(checked);
        }
    }

    fn push_thematic_break(&mut self) {
        self.close_open_paragraphs();
        self.add_paragraph_to_parent(Paragraph::new_horizontal_rule());
    }

    fn start_paragraph(&mut self, paragraph_type: ParagraphType) -> &mut ParagraphContext {
        self.stack
            .push(BlockContext::Paragraph(ParagraphContext::new(
                paragraph_type,
            )));
        match self.stack.last_mut() {
            Some(BlockContext::Paragraph(context)) => context,
            _ => unreachable!(),
        }
    }

    fn ensure_paragraph(&mut self) -> &mut ParagraphContext {
        // Table cells and definition-list terms both accumulate inline content
        // directly in their own context rather than in a nested paragraph.
        match self.stack.last() {
            Some(BlockContext::TableCell { .. }) => {
                return match self.stack.last_mut() {
                    Some(BlockContext::TableCell { context, .. }) => context,
                    _ => unreachable!("TableCell context should exist"),
                };
            }
            Some(BlockContext::DefinitionTitle { .. }) => {
                return match self.stack.last_mut() {
                    Some(BlockContext::DefinitionTitle { context }) => context,
                    _ => unreachable!("DefinitionTitle context should exist"),
                };
            }
            _ => {}
        }

        let needs_new = !matches!(self.stack.last(), Some(BlockContext::Paragraph(_)));
        if needs_new {
            self.start_paragraph(ParagraphType::Text);
        }

        match self.stack.last_mut() {
            Some(BlockContext::Paragraph(context)) => context,
            _ => unreachable!("Paragraph context should exist after initialization"),
        }
    }

    fn current_table_in_head(&self) -> bool {
        for ctx in self.stack.iter().rev() {
            if let BlockContext::Table { in_head, .. } = ctx {
                return *in_head;
            }
        }
        false
    }

    fn finish_paragraph(&mut self) {
        if let Some(BlockContext::Paragraph(context)) = self.stack.pop() {
            let is_alert_marker = context.spans.is_empty()
                && context.inline_stack.is_empty()
                && matches!(
                    self.stack.last(),
                    Some(BlockContext::Quote { alert: Some(_), children }) if children.is_empty()
                );
            if is_alert_marker {
                return;
            }
            let paragraph = context.finish();
            self.add_paragraph_to_parent(paragraph);
        }
    }

    fn close_open_paragraphs(&mut self) {
        while matches!(self.stack.last(), Some(BlockContext::Paragraph(_))) {
            self.finish_paragraph();
        }
    }

    /// Number of finished paragraphs in the container at the given level.
    fn paragraph_count(&self, level: usize) -> usize {
        match self.stack.get(level) {
            Some(BlockContext::Document { paragraphs })
            | Some(BlockContext::ListItem { paragraphs, .. }) => paragraphs.len(),
            Some(
                BlockContext::Quote { children, .. } | BlockContext::Footnote { children, .. },
            ) => children.len(),
            _ => 0,
        }
    }

    /// Appends an empty text paragraph to the current parent. Used to
    /// reconstruct empty paragraphs that `pulldown-cmark` drops between blocks.
    fn push_empty_paragraph(&mut self) {
        self.add_paragraph_to_parent(Paragraph::new_text());
    }

    fn add_paragraph_to_parent(&mut self, paragraph: Paragraph) {
        if let Some(parent) = self.stack.last_mut() {
            match parent {
                BlockContext::Document { paragraphs } => paragraphs.push(paragraph),
                BlockContext::Quote { children, .. } | BlockContext::Footnote { children, .. } => {
                    children.push(paragraph)
                }
                BlockContext::ListItem {
                    paragraphs: items, ..
                } => items.push(paragraph),
                // A paragraph that reached a list without an item of its own
                // (malformed input) counts as a plain item.
                BlockContext::List {
                    runs, footnotes, ..
                } => Self::add_item_to_list(runs, footnotes, vec![paragraph], None),
                BlockContext::Paragraph(context) => {
                    context.push_nested_paragraph(paragraph);
                }
                BlockContext::TableCell { context, .. } => {
                    context.push_nested_paragraph(paragraph);
                }
                BlockContext::DefinitionDefinition { paragraphs } => paragraphs.push(paragraph),
                BlockContext::Table { .. }
                | BlockContext::TableRow { .. }
                | BlockContext::DefinitionList { .. }
                | BlockContext::DefinitionTitle { .. } => {
                    // These only hold their own structured children; a stray
                    // block paragraph here has nowhere meaningful to go.
                }
            }
        }
    }

    /// The paragraphs a finished list contributes: one per run of same-kind
    /// items (see [`ListRun`]), in document order. Usually exactly one — a list
    /// only splits where the author mixed plain and task items.
    fn finish_list(ordered: bool, runs: Vec<ListRun>) -> Vec<Paragraph> {
        let plain = |entries| {
            if ordered {
                Paragraph::new_ordered_list().with_entries(entries)
            } else {
                Paragraph::new_unordered_list().with_entries(entries)
            }
        };
        if runs.is_empty() {
            // A list with no items at all still stands for something the author
            // wrote, so keep the (empty) list paragraph.
            return vec![plain(Vec::new())];
        }
        runs.into_iter()
            .map(|run| match run {
                ListRun::Plain(entries) => plain(entries),
                ListRun::Tasks(items) => Paragraph::new_checklist().with_checklist_items(items),
            })
            .collect()
    }

    /// Fold a finished list item into its enclosing list, appending it to the
    /// open run of its kind or starting a new one (see [`ListRun`]).
    fn add_item_to_list(
        runs: &mut Vec<ListRun>,
        footnotes: &mut Vec<Paragraph>,
        paragraphs: Vec<Paragraph>,
        checklist_state: Option<bool>,
    ) {
        match checklist_state {
            Some(checked) => {
                let item = Self::build_checklist_item(paragraphs, checked, footnotes);
                match runs.last_mut() {
                    Some(ListRun::Tasks(items)) => items.push(item),
                    _ => runs.push(ListRun::Tasks(vec![item])),
                }
            }
            None => match runs.last_mut() {
                Some(ListRun::Plain(entries)) => entries.push(paragraphs),
                _ => runs.push(ListRun::Plain(vec![paragraphs])),
            },
        }
    }

    fn build_checklist_item(
        paragraphs: Vec<Paragraph>,
        checked: bool,
        footnotes: &mut Vec<Paragraph>,
    ) -> ChecklistItem {
        let mut item = ChecklistItem::new(checked);
        let mut content = Vec::new();

        for paragraph in paragraphs {
            match paragraph {
                Paragraph::Checklist { mut items } => item.children.append(&mut items),
                // A task item's children are checklist items, full stop — so a
                // plain list nested under one (including the plain runs a mixed
                // nested list splits into) joins as unchecked items rather than
                // being dropped.
                Paragraph::UnorderedList { entries } | Paragraph::OrderedList { entries } => {
                    item.children.extend(
                        entries
                            .into_iter()
                            .map(|entry| Self::build_checklist_item(entry, false, footnotes)),
                    );
                }
                Paragraph::Text { content: mut spans }
                | Paragraph::Header1 { content: mut spans }
                | Paragraph::Header2 { content: mut spans }
                | Paragraph::Header3 { content: mut spans }
                | Paragraph::Header4 { content: mut spans }
                | Paragraph::Header5 { content: mut spans }
                | Paragraph::Header6 { content: mut spans }
                | Paragraph::CodeBlock {
                    content: mut spans, ..
                } => {
                    if spans.is_empty() {
                        continue;
                    }
                    if !content.is_empty() {
                        content.push(Span::new_text("\n"));
                    }
                    content.append(&mut spans);
                }
                // There is no place for it, so it comes after the list.
                footnote @ Paragraph::Footnote { .. } => footnotes.push(footnote),
                _ => {}
            }
        }

        item.content = content;
        item
    }
}

/// A stretch of consecutive list items of one kind, collected while a Markdown
/// list is open.
///
/// Markdown lets one list mix items with and without a task marker; a document
/// has no such paragraph — `Paragraph::Checklist` cannot say "this item had no
/// checkbox", and a plain list cannot carry one. Rather than forcing every item
/// into whichever kind appeared first (which used to drop the others), the list
/// is cut at each change of kind and each run becomes a paragraph of its own.
enum ListRun {
    /// Items without a checkbox; each is one entry's paragraphs.
    Plain(Vec<Vec<Paragraph>>),
    /// Items with a `[ ]` / `[x]` marker.
    Tasks(Vec<ChecklistItem>),
}

enum BlockContext {
    Document {
        paragraphs: Vec<Paragraph>,
    },
    Quote {
        alert: Option<AlertKind>,
        children: Vec<Paragraph>,
    },
    Footnote {
        label: String,
        children: Vec<Paragraph>,
    },
    List {
        ordered: bool,
        /// The list's items, in order, grouped into runs of the same kind. A
        /// document has no list that mixes plain and task items, so a Markdown
        /// list that does becomes one paragraph per run.
        runs: Vec<ListRun>,
        /// The footnotes from task items, which can't contain any.
        footnotes: Vec<Paragraph>,
    },
    ListItem {
        paragraphs: Vec<Paragraph>,
        checklist_state: Option<bool>,
    },
    Paragraph(ParagraphContext),
    Table {
        rows: Vec<TableRow>,
        in_head: bool,
        /// One for each column.
        alignments: Vec<Option<Alignment>>,
    },
    TableRow {
        cells: Vec<TableCell>,
    },
    TableCell {
        is_header: bool,
        context: ParagraphContext,
    },
    DefinitionList {
        items: Vec<DefinitionItem>,
    },
    DefinitionTitle {
        context: ParagraphContext,
    },
    DefinitionDefinition {
        paragraphs: Vec<Paragraph>,
    },
}

fn is_open_tag(tag: &str, name: &str) -> bool {
    let prefix = format!("<{}", name);
    tag.starts_with(&prefix) && !tag.starts_with("</") && tag.contains('>')
}

fn is_close_tag(tag: &str, name: &str) -> bool {
    let prefix = format!("</{}", name);
    tag.starts_with(&prefix) && tag.contains('>')
}

/// Records a definition-list term, starting a new item when the previous one
/// already carries a definition so that consecutive terms are grouped together.
fn add_definition_term(items: &mut Vec<DefinitionItem>, term: Vec<Span>) {
    let start_new = items
        .last()
        .map(|item| !item.definition.is_empty())
        .unwrap_or(true);
    if start_new {
        items.push(DefinitionItem::new());
    }
    items
        .last_mut()
        .expect("definition item present")
        .terms
        .push(term);
}

/// Folds a `<dd>`/`:` description into the current item's single definition as
/// consecutive paragraphs, creating an item first if a description appears
/// before any term.
fn add_definition_description(items: &mut Vec<DefinitionItem>, paragraphs: Vec<Paragraph>) {
    if items.is_empty() {
        items.push(DefinitionItem::new());
    }
    items
        .last_mut()
        .expect("definition item present")
        .definition
        .extend(paragraphs);
}

struct ParagraphContext {
    paragraph_type: ParagraphType,
    /// The language of a code block.
    language: Option<String>,
    spans: Vec<Span>,
    inline_stack: Vec<Span>,
}

impl ParagraphContext {
    fn new(paragraph_type: ParagraphType) -> Self {
        Self {
            paragraph_type,
            language: None,
            spans: Vec::new(),
            inline_stack: Vec::new(),
        }
    }

    fn span_target_mut(&mut self) -> &mut Vec<Span> {
        if let Some(parent) = self.inline_stack.last_mut() {
            &mut parent.children
        } else {
            &mut self.spans
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = text.replace('\u{2005}', " ");
        let span = Span::new_text(normalized);
        self.push_span(span);
    }

    fn push_soft_break(&mut self) {
        let target = self.span_target_mut();

        if let Some(last) = target.last_mut() {
            if Self::is_plain(last) {
                if last.ends_with_whitespace() {
                    return;
                }

                last.text.push(' ');
                return;
            }
        }

        target.push(Span::new_text(" "));
    }

    fn push_hard_break(&mut self) {
        let inline_active = !self.inline_stack.is_empty();
        let target = self.span_target_mut();

        if inline_active {
            if let Some(last) = target.last_mut() {
                if Self::is_plain(last) {
                    last.text.push('\n');
                    return;
                }
            }
        }

        target.push(Span::new_text("\n"));
    }

    fn push_code(&mut self, text: &str) {
        let mut span = Span::new_styled(InlineStyle::Code);
        if !text.is_empty() {
            span.children.push(Span::new_text(text));
        }
        self.push_span(span);
    }

    fn push_nested_paragraph(&mut self, paragraph: Paragraph) {
        match paragraph {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content }
            | Paragraph::CodeBlock { content, .. } => {
                for span in content {
                    self.push_span(span);
                }
            }
            _ => {}
        }
    }

    fn start_inline(&mut self, span: Span) {
        self.inline_stack.push(span);
    }

    fn end_inline(&mut self, style: InlineStyle) {
        if let Some(mut span) = self.inline_stack.pop() {
            if span.style == InlineStyle::Link {
                span.strip_redundant_link_description();
                if let Some(target) = span.link_target.clone() {
                    if span.is_content_empty() && !target.contains(':') {
                        span.text = target;
                    }
                }
            }
            if span.style != style
                && !(span.style == InlineStyle::Link && style == InlineStyle::Link)
            {
                // Style mismatch; keep span as-is
            }
            self.push_span(span);
        }
    }

    fn push_span(&mut self, span: Span) {
        if let Some(parent) = self.inline_stack.last_mut() {
            Self::append_span(&mut parent.children, span);
        } else {
            Self::append_span(&mut self.spans, span);
        }
    }

    fn append_span(target: &mut Vec<Span>, span: Span) {
        if let Some(last) = target.last_mut() {
            if Self::can_merge(last, &span) {
                last.text.push_str(&span.text);
                return;
            }
        }
        target.push(span);
    }

    fn can_merge(a: &Span, b: &Span) -> bool {
        Self::is_plain(a) && Self::is_plain(b) && !a.text.contains('\n') && !b.text.contains('\n')
    }

    /// Whether the span consists of nothing but text.
    fn is_plain(span: &Span) -> bool {
        span.style == InlineStyle::None
            && span.link_target.is_none()
            && span.children.is_empty()
            && span.raw.is_none()
    }

    fn finish(mut self) -> Paragraph {
        while let Some(span) = self.inline_stack.pop() {
            self.push_span(span);
        }

        // Strip trailing newline from code block content (added by pulldown_cmark)
        if self.paragraph_type == ParagraphType::CodeBlock {
            if let Some(last) = self.spans.last_mut() {
                if last.text.ends_with('\n') {
                    last.text.pop();
                }
            }
        }

        let paragraph = Paragraph::new(self.paragraph_type).with_content(self.spans);
        match self.language {
            Some(language) => paragraph.with_language(Some(&language)),
            None => paragraph,
        }
    }
}

const LINE_WIDTH: usize = 80;

/// Serializes a [`Document`] structure back to Markdown, including metadata.
///
/// # Examples
///
/// ```
/// use tdoc::{Document, Paragraph, Span};
/// use tdoc::markdown;
///
/// let paragraph = Paragraph::new_text().with_content(vec![Span::new_text("Hello")]);
/// let document = Document::new().with_paragraphs(vec![paragraph]);
///
/// let mut output = Vec::new();
/// markdown::write(&mut output, &document).unwrap();
/// assert_eq!(String::from_utf8(output).unwrap(), "Hello\n");
/// ```
///
/// With metadata:
///
/// ```
/// use tdoc::{Document, Paragraph, Span};
/// use tdoc::markdown;
/// use tdoc::metadata::{Metadata, Value};
///
/// let mut meta = Metadata::new();
/// meta.insert("title".to_string(), Value::String("Test".to_string()));
///
/// let paragraph = Paragraph::new_text().with_content(vec![Span::new_text("Hello")]);
/// let document = Document::new()
///     .with_metadata(meta)
///     .with_paragraphs(vec![paragraph]);
///
/// let mut output = Vec::new();
/// markdown::write(&mut output, &document).unwrap();
/// let result = String::from_utf8(output).unwrap();
/// assert!(result.starts_with("---\n"));
/// assert!(result.contains("title: Test"));
/// ```
pub fn write<W: Write>(writer: &mut W, document: &Document) -> std::io::Result<()> {
    // Write metadata if present
    if let Some(ref meta) = document.metadata {
        let yaml = metadata::serialize(meta).map_err(std::io::Error::other)?;
        if !yaml.is_empty() {
            writer.write_all(yaml.as_bytes())?;
            // Add a blank line after metadata
            writer.write_all(b"\n")?;
        }
    }

    write_paragraphs(writer, &document.paragraphs, "", "")
}

/// Writes `document`, an edited copy of `original.document()`, by copying the
/// source text of everything that is unchanged. Only new and edited paragraphs are
/// written anew, so markup that has no place in the document model survives as
/// long as nobody touches the paragraph it belongs to. In lists and quotes, this
/// goes for each of the paragraphs inside.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::{markdown, Span};
///
/// let source = "Title\n=====\n\n<!-- A comment -->\n\nHello\n\n* One\n* Two\n";
/// let original = markdown::parse_with_source(Cursor::new(source)).unwrap();
///
/// let mut document = original.document().clone();
/// document.paragraphs[1].content_mut().push(Span::new_text(" World"));
///
/// let mut output = Vec::new();
/// markdown::write_spliced(&mut output, &original, &document).unwrap();
/// assert_eq!(
///     String::from_utf8(output).unwrap(),
///     "Title\n=====\n\n<!-- A comment -->\n\nHello World\n\n* One\n* Two\n"
/// );
/// ```
pub fn write_spliced<W: Write>(
    writer: &mut W,
    original: &SourceDocument,
    document: &Document,
) -> std::io::Result<()> {
    // Without any content to preserve, there is no formatting to stick to.
    if original.document().paragraphs.is_empty() && original.source().trim().is_empty() {
        return write(writer, document);
    }

    let content = source::splice(original, &document.paragraphs, &MarkdownSyntax)?;
    if document.metadata == original.document().metadata {
        writer.write_all(original.preamble().as_bytes())?;
    } else if let Some(meta) = &document.metadata {
        let yaml = metadata::serialize(meta).map_err(std::io::Error::other)?;
        writer.write_all(
            yaml.replace('\n', source::line_break(original.source()))
                .as_bytes(),
        )?;
        if original.preamble().is_empty() {
            writer.write_all(source::line_break(original.source()).as_bytes())?;
        }
    }
    writer.write_all(content.as_bytes())
}

fn write_paragraphs<W: Write>(
    writer: &mut W,
    paragraphs: &[Paragraph],
    prefix: &str,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    for (i, paragraph) in paragraphs.iter().enumerate() {
        if i > 0 {
            if !continuation_prefix.is_empty() {
                write!(writer, "{}", continuation_prefix)?;
            }
            writeln!(writer)?;

            if needs_block_separator(&paragraphs[i - 1], paragraph) {
                write_block_separator(writer, continuation_prefix)?;
            }
        }
        let mut current_prefix = if i == 0 { prefix } else { continuation_prefix };

        if i == 0
            && !prefix.is_empty()
            && prefix != continuation_prefix
            && needs_block_prefix_line(paragraph)
        {
            writer.write_all(prefix.as_bytes())?;
            writer.write_all(b"\n")?;
            current_prefix = continuation_prefix;
        }
        write_paragraph(writer, paragraph, current_prefix, continuation_prefix)?;
    }
    Ok(())
}

/// Writes the separator that keeps two adjacent blocks from being read as one:
/// an HTML comment on its own line, then a blank line. The comment carries no
/// visible content and is dropped again on import.
fn write_block_separator<W: Write>(
    writer: &mut W,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    writeln!(writer, "{}<!-- -->", continuation_prefix)?;
    if !continuation_prefix.is_empty() {
        write!(writer, "{}", continuation_prefix)?;
    }
    writeln!(writer)
}

/// Whether an HTML comment has to be written between `previous` and `current`
/// to stop Markdown from reading the two as one block.
///
/// Both cases involve a definition list, because a blank line means something
/// *inside* one: it is how items of the same list are separated. So two lists in
/// a row would fuse into one, and a list whose first item has no term would take
/// the block above it as that term — a `:` line binds to whatever precedes it. A
/// comment breaks the adjacency in both cases without adding visible content.
///
/// Markdown has no spelling for a term-less description, so such a list still
/// degrades to a paragraph on re-import; what the separator saves is the
/// neighbour above it.
fn needs_block_separator(previous: &Paragraph, current: &Paragraph) -> bool {
    if !matches!(current, Paragraph::DefinitionList { .. }) {
        return false;
    }
    matches!(previous, Paragraph::DefinitionList { .. }) || starts_without_a_term(current)
}

/// Whether a definition list opens with an item that has no term, which makes
/// its leading `: ` line liable to attach to whatever precedes the list.
fn starts_without_a_term(paragraph: &Paragraph) -> bool {
    match paragraph {
        Paragraph::DefinitionList { items } => items.first().is_some_and(|item| {
            item.terms
                .iter()
                .all(|term| term.iter().all(|span| span.is_content_empty()))
        }),
        _ => false,
    }
}

fn needs_block_prefix_line(paragraph: &Paragraph) -> bool {
    matches!(
        paragraph,
        Paragraph::OrderedList { .. }
            | Paragraph::UnorderedList { .. }
            | Paragraph::Checklist { .. }
    )
}

fn write_paragraph<W: Write>(
    writer: &mut W,
    paragraph: &Paragraph,
    prefix: &str,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    match paragraph {
        Paragraph::Text { content } => {
            let content = render_spans_to_string(content)?;
            write_wrapped_lines(writer, prefix, continuation_prefix, &content)?;
        }
        Paragraph::CodeBlock { language, content } => {
            let language = language.as_deref().unwrap_or_default();
            write_code_block(writer, prefix, continuation_prefix, language, content)?;
        }
        Paragraph::Header1 { content } => {
            write_heading(writer, prefix, "#", content)?;
        }
        Paragraph::Header2 { content } => {
            write_heading(writer, prefix, "##", content)?;
        }
        Paragraph::Header3 { content } => {
            write_heading(writer, prefix, "###", content)?;
        }
        Paragraph::Header4 { content } => {
            write_heading(writer, prefix, "####", content)?;
        }
        Paragraph::Header5 { content } => {
            write_heading(writer, prefix, "#####", content)?;
        }
        Paragraph::Header6 { content } => {
            write_heading(writer, prefix, "######", content)?;
        }
        Paragraph::Quote { .. } | Paragraph::Alert { .. } => {
            let (alert, children) = (paragraph.alert(), paragraph.children());
            let quote_prefix = format!("{}> ", prefix);
            let quote_continuation = format!("{}> ", continuation_prefix);

            if let Some(alert) = alert {
                writeln!(writer, "{quote_prefix}{}", alert_marker(alert))?;
                if children.iter().all(source::is_empty) {
                    return Ok(());
                }
                // Some blocks have to be apart from the line above.
                let mut first = Vec::new();
                write_paragraph(&mut first, &children[0], "", "")?;
                if !can_follow_alert_marker(&children[0], &String::from_utf8_lossy(&first)) {
                    writeln!(writer, "{}", quote_continuation.trim_end())?;
                }
                let prefix = &quote_continuation;
                write_paragraph(writer, &children[0], prefix, prefix)?;
            }
            let written = usize::from(alert.is_some());
            for (idx, child) in children.iter().enumerate().skip(written) {
                if idx > 0 {
                    write!(writer, "{}", quote_continuation)?;
                    writeln!(writer)?;

                    if needs_block_separator(&children[idx - 1], child) {
                        write_block_separator(writer, &quote_continuation)?;
                    }
                }
                // The marker of a list item is only in front of the first one.
                let prefix = if idx == 0 {
                    &quote_prefix
                } else {
                    &quote_continuation
                };
                write_paragraph(writer, child, prefix, &quote_continuation)?;
            }
        }
        Paragraph::Footnote { label, children } => {
            let marker = footnote_marker(label);
            if children.iter().all(source::is_empty) {
                return writeln!(writer, "{prefix}{}", marker.trim_end());
            }
            let first_prefix = format!("{prefix}{marker}");
            let continuation = format!("{continuation_prefix}{FOOTNOTE_INDENTATION}");
            let mut output = Vec::new();
            write_paragraphs(&mut output, children, &first_prefix, &continuation)?;
            // Blank lines don't need the indentation.
            for line in output.split_inclusive(|byte| *byte == b'\n') {
                if line.strip_suffix(b"\n") == Some(continuation.as_bytes()) {
                    writeln!(writer, "{continuation_prefix}")?;
                } else {
                    writer.write_all(line)?;
                }
            }
        }
        Paragraph::UnorderedList { entries } => {
            for entry in entries {
                let bullet_prefix = format!("{}- ", prefix);
                let bullet_continuation = format!("{}  ", continuation_prefix);

                write_paragraphs(writer, entry, &bullet_prefix, &bullet_continuation)?;
            }
        }
        Paragraph::OrderedList { entries } => {
            for (i, entry) in entries.iter().enumerate() {
                let marker = format!("{}. ", i + 1);
                let bullet_prefix = format!("{}{}", prefix, marker);
                let bullet_continuation =
                    format!("{}{}", continuation_prefix, " ".repeat(marker.len()));

                write_paragraphs(writer, entry, &bullet_prefix, &bullet_continuation)?;
            }
        }
        Paragraph::Checklist { items } => {
            write_checklist_items(writer, items, prefix, continuation_prefix)?;
        }
        Paragraph::Table { rows } => {
            write_table(writer, rows, prefix, continuation_prefix)?;
        }
        Paragraph::HorizontalRule => {
            // A thematic break. The caller separates paragraphs with a blank
            // line, so `---` never fuses with a preceding paragraph to form a
            // setext heading underline.
            writeln!(writer, "{}---", prefix)?;
        }
        Paragraph::DefinitionList { items } => {
            write_definition_list(writer, items, prefix, continuation_prefix)?;
        }
    }
    Ok(())
}

/// What the lines of a footnote have in front of them, except for the first one.
const FOOTNOTE_INDENTATION: &str = "    ";

/// What refers to a footnote.
fn footnote_reference(label: &str) -> String {
    let mut output = String::from("[^");
    let mut is_escaped = false;
    for ch in label.trim().chars() {
        match ch {
            '[' | ']' if !is_escaped => output.push('-'),
            ch if ch.is_whitespace() => output.push(' '),
            ch => output.push(ch),
        }
        is_escaped = ch == '\\' && !is_escaped;
    }
    if is_escaped {
        output.pop();
    }
    output.push(']');
    output
}

fn footnote_marker(label: &str) -> String {
    format!("{}: ", footnote_reference(label))
}

fn alert_marker(alert: &AlertKind) -> String {
    format!("[!{}]", alert.name())
}

/// Whether a block with the given source can be directly below the first line of an
/// alert. That line is a paragraph to Markdown, which has to end there, unless the
/// block is the rest of it.
fn can_follow_alert_marker(paragraph: &Paragraph, source: &str) -> bool {
    let line = source.lines().next().unwrap_or_default().trim_end();
    match paragraph {
        Paragraph::Text { .. } => {
            !line.is_empty()
                && !line.starts_with(['=', '-', '|', ':', '<', ' ', '\t'])
                && !line.starts_with("[^")
        }
        Paragraph::CodeBlock { .. } => line.starts_with("```") || line.starts_with("~~~"),
        Paragraph::Quote { .. } | Paragraph::Alert { .. } => line.starts_with('>'),
        Paragraph::OrderedList { .. } => line.starts_with("1. ") || line.starts_with("1) "),
        Paragraph::UnorderedList { .. } | Paragraph::Checklist { .. } => ["- ", "* ", "+ "]
            .iter()
            .any(|marker| line.starts_with(marker)),
        Paragraph::Table { .. }
        | Paragraph::HorizontalRule
        | Paragraph::DefinitionList { .. }
        | Paragraph::Footnote { .. } => false,
        // The other way to write a heading is to underline it.
        _ => line.starts_with('#'),
    }
}

/// Serializes a definition list using the PHP Markdown Extra / kramdown syntax
/// understood by pulldown-cmark: each term on its own line, followed by its
/// definition introduced by a single `: ` marker. Groups are separated by a
/// blank line.
fn write_definition_list<W: Write>(
    writer: &mut W,
    items: &[DefinitionItem],
    prefix: &str,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    for (item_idx, item) in items.iter().enumerate() {
        if item_idx > 0 {
            if !continuation_prefix.is_empty() {
                write!(writer, "{}", continuation_prefix)?;
            }
            writeln!(writer)?;
        }

        for (term_idx, term) in item.terms.iter().enumerate() {
            let term_prefix = if item_idx == 0 && term_idx == 0 {
                prefix
            } else {
                continuation_prefix
            };
            let content = render_spans_to_string(term)?;
            // A term starts a line in block context, so a leading `-`, `#`, `>`
            // or `1.` has to be escaped — otherwise it reparses as a list,
            // heading or quote and the definition list falls apart.
            write_wrapped_lines(writer, term_prefix, continuation_prefix, &content)?;
        }

        // The definition is a single description however many blocks it holds:
        // only the first one carries the `: ` marker, the rest are indented
        // beneath it as continuation content.
        let definition_prefix = format!("{}: ", continuation_prefix);
        let definition_continuation = format!("{}  ", continuation_prefix);
        write_paragraphs(
            writer,
            &item.definition,
            &definition_prefix,
            &definition_continuation,
        )?;
    }
    Ok(())
}

fn alignment_of(alignment: pulldown_cmark::Alignment) -> Option<Alignment> {
    match alignment {
        pulldown_cmark::Alignment::None => None,
        pulldown_cmark::Alignment::Left => Some(Alignment::Left),
        pulldown_cmark::Alignment::Center => Some(Alignment::Center),
        pulldown_cmark::Alignment::Right => Some(Alignment::Right),
    }
}

fn build_table(mut rows: Vec<TableRow>, alignments: &[Option<Alignment>]) -> Paragraph {
    for row in &mut rows {
        for (cell, alignment) in row.cells.iter_mut().zip(alignments) {
            cell.alignment = *alignment;
        }
    }
    Paragraph::new_table().with_rows(rows)
}

fn write_table<W: Write>(
    writer: &mut W,
    rows: &[TableRow],
    prefix: &str,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }

    let column_count = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    if column_count == 0 {
        return Ok(());
    }

    let mut cell_text: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut texts = Vec::with_capacity(column_count);
        for col in 0..column_count {
            let text = match row.cells.get(col) {
                Some(cell) => encode_table_cell(&cell.content)?,
                None => String::new(),
            };
            texts.push(text);
        }
        cell_text.push(texts);
    }

    let mut widths = vec![3usize; column_count];
    for row in &cell_text {
        for (col, text) in row.iter().enumerate() {
            let w = text.chars().count();
            if w > widths[col] {
                widths[col] = w;
            }
        }
    }

    let header_is_explicit = rows
        .first()
        .map(|row| !row.cells.is_empty() && row.cells.iter().all(|cell| cell.is_header))
        .unwrap_or(false);

    let write_row = |writer: &mut W, prefix: &str, row: &[String]| -> std::io::Result<()> {
        write!(writer, "{}|", prefix)?;
        for (col, text) in row.iter().enumerate() {
            let pad = widths[col].saturating_sub(text.chars().count());
            write!(writer, " {}{} |", text, " ".repeat(pad))?;
        }
        writeln!(writer)?;
        Ok(())
    };

    let write_separator = |writer: &mut W, prefix: &str| -> std::io::Result<()> {
        write!(writer, "{}|", prefix)?;
        for (col, &w) in widths.iter().enumerate() {
            // Markdown has one alignment per column, so the first cell that has one decides.
            let cells = rows.iter().filter_map(|row| row.cells.get(col));
            let (start, end) = match cells.flat_map(|cell| cell.alignment).next() {
                None => ("-", "-"),
                Some(Alignment::Left) => (":", "-"),
                Some(Alignment::Center) => (":", ":"),
                Some(Alignment::Right) => ("-", ":"),
            };
            write!(writer, "{start}{}{end}|", "-".repeat(w))?;
        }
        writeln!(writer)?;
        Ok(())
    };

    if header_is_explicit {
        write_row(writer, prefix, &cell_text[0])?;
        write_separator(writer, continuation_prefix)?;
        for row in cell_text.iter().skip(1) {
            write_row(writer, continuation_prefix, row)?;
        }
    } else {
        // GFM requires a separator row; synthesize an empty header above the data.
        let empty_header: Vec<String> = widths.iter().map(|_| String::new()).collect();
        write_row(writer, prefix, &empty_header)?;
        write_separator(writer, continuation_prefix)?;
        for row in &cell_text {
            write_row(writer, continuation_prefix, row)?;
        }
    }

    Ok(())
}

fn encode_table_cell(spans: &[Span]) -> std::io::Result<String> {
    let rendered = render_spans_to_string(spans)?;
    // Flatten newlines — pipe tables are single-line per cell — and escape pipes.
    let flattened = restore_source(&rendered).replace('\n', " ");
    Ok(flattened.replace('|', "\\|"))
}

fn write_checklist_items<W: Write>(
    writer: &mut W,
    items: &[ChecklistItem],
    prefix: &str,
    continuation_prefix: &str,
) -> std::io::Result<()> {
    for item in items {
        let marker = if item.checked { 'x' } else { ' ' };
        let content = render_spans_to_string(&item.content)?;
        let first_prefix = format!("{}- [{}] ", prefix, marker);
        let continuation = format!("{}{}", continuation_prefix, " ".repeat(6));
        write_wrapped_lines(writer, &first_prefix, &continuation, &content)?;

        if !item.children.is_empty() {
            let child_prefix = format!("{}  ", prefix);
            let child_continuation = format!("{}  ", continuation_prefix);
            write_checklist_items(writer, &item.children, &child_prefix, &child_continuation)?;
        }
    }
    Ok(())
}

/// The language as it can be written behind a fence.
fn language_line(language: &str) -> String {
    language.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A fence of tildes that is longer than all others in the code.
fn tilde_fence(code: &str) -> String {
    let longest = code
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.len() - line.trim_start_matches('~').len()
        })
        .max()
        .unwrap_or(0);
    "~".repeat((longest + 1).max(3))
}

fn write_code_block<W: Write>(
    writer: &mut W,
    prefix: &str,
    continuation_prefix: &str,
    language: &str,
    spans: &[Span],
) -> std::io::Result<()> {
    let mut content = String::new();
    for span in spans {
        collect_plain_text(span, &mut content);
    }
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");

    // The code may contain a fence itself, so this one has to be longer.
    let longest = normalized
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.len() - line.trim_start_matches('`').len()
        })
        .max()
        .unwrap_or(0);
    let mut fence = "`".repeat((longest + 1).max(3));
    let language = language_line(language);
    if language.contains('`') {
        // Not possible behind a fence of backticks.
        fence = tilde_fence(&normalized);
    }
    writeln!(writer, "{}{}{}", prefix, fence, language)?;

    if !normalized.is_empty() {
        let mut ends_with_newline = false;

        for chunk in normalized.split_inclusive('\n') {
            ends_with_newline = chunk.ends_with('\n');
            write!(writer, "{}{}", continuation_prefix, chunk)?;
        }

        if !ends_with_newline {
            writeln!(writer)?;
        }
    }

    writeln!(writer, "{}{}", continuation_prefix, fence)?;
    Ok(())
}

fn write_spans<W: Write>(
    writer: &mut W,
    spans: &[Span],
    state: &mut LineState<'_>,
    next_char: Option<char>,
) -> std::io::Result<()> {
    for (idx, span) in spans.iter().enumerate() {
        let has_more = idx + 1 < spans.len();
        // The character that will follow this span is the first one emitted by
        // any later sibling, falling back to the caller's `next_char`.
        let following = first_emitted_char(&spans[idx + 1..]).or(next_char);
        write_span(writer, span, state, has_more, following)?;
    }
    Ok(())
}

fn write_span<W: Write>(
    writer: &mut W,
    span: &Span,
    state: &mut LineState<'_>,
    has_more_siblings: bool,
    next_char: Option<char>,
) -> std::io::Result<()> {
    if let Some(source) = span.raw_source(SourceFormat::Markdown) {
        return state.write_chunk(writer, &protect_source(source));
    }
    match span.style {
        InlineStyle::Link => {
            if let Some(target) = &span.link_target {
                if span.has_content() {
                    state.write_chunk(writer, "[")?;
                    // The link content is immediately followed by `]`.
                    write_span_content(writer, span, state, has_more_siblings, Some(']'))?;
                    let closing = format!("]({})", escape_link_destination(target));
                    state.write_chunk(writer, &closing)?;
                } else {
                    let autop = format!("<{}>", escape_link_destination(target));
                    state.write_chunk(writer, &autop)?;
                }
                Ok(())
            } else {
                write_span_content(writer, span, state, has_more_siblings, next_char)
            }
        }
        InlineStyle::Code => write_code_span(writer, span, state),
        InlineStyle::Footnote => {
            state.write_chunk(writer, &protect_source(&footnote_reference(&span.text)))
        }
        style => {
            // Emphasis with `_` does not work intraword in CommonMark/GFM, so
            // pick the delimiter based on the surrounding characters.
            let (begin_tag, end_tag) = if style == InlineStyle::Italic {
                italic_tags(state.last_char, next_char)
            } else {
                inline_tags(style)
            };
            // Skip empty styled spans — emitting bare delimiters like `__`
            // produces literal underscores once Markdown is re-parsed.
            if !span.has_content() {
                return Ok(());
            }
            if !begin_tag.is_empty() {
                state.write_chunk(writer, begin_tag)?;
            }
            // Inside the span the content is immediately followed by the end tag.
            let content_next = end_tag.chars().next().or(next_char);
            write_span_content(writer, span, state, has_more_siblings, content_next)?;
            if !end_tag.is_empty() {
                state.write_chunk(writer, end_tag)?;
            }
            Ok(())
        }
    }
}

fn write_span_content<W: Write>(
    writer: &mut W,
    span: &Span,
    state: &mut LineState<'_>,
    has_more_siblings: bool,
    next_char: Option<char>,
) -> std::io::Result<()> {
    if !span.text.is_empty() {
        write_plain_text(
            writer,
            &span.text,
            has_more_siblings || !span.children.is_empty(),
            state,
        )?;
    }

    for (idx, child) in span.children.iter().enumerate() {
        let child_has_more = idx + 1 < span.children.len() || has_more_siblings;
        let following = first_emitted_char(&span.children[idx + 1..]).or(next_char);
        write_span(writer, child, state, child_has_more, following)?;
    }

    Ok(())
}

/// Chooses the emphasis delimiter for an italic span.
///
/// CommonMark/GFM does not recognise `_` emphasis when a delimiter is adjacent
/// to a "word" character (intraword emphasis), so `_durch_gestrichen` would lose
/// its emphasis on re-parse. `*` has no such restriction. We therefore prefer
/// `_` (which keeps directly-nested bold/italic such as `**_x_**` unambiguous)
/// but fall back to `*` whenever either neighbouring character would make `_`
/// intraword.
fn italic_tags(prev: Option<char>, next: Option<char>) -> (&'static str, &'static str) {
    fn boundary_safe(ch: Option<char>) -> bool {
        // `_` only fails to open/close when it sits directly against a "word"
        // character; whitespace, punctuation, quotes, and the string boundary
        // are all fine. Treat any non-alphanumeric character as a safe boundary.
        match ch {
            None => true,
            Some(ch) => !ch.is_alphanumeric(),
        }
    }

    if boundary_safe(prev) && boundary_safe(next) {
        ("_", "_")
    } else {
        ("*", "*")
    }
}

/// Returns the first character that the given spans would emit, or `None` if
/// they emit nothing. Used to look ahead when choosing emphasis delimiters.
fn first_emitted_char(spans: &[Span]) -> Option<char> {
    spans.iter().find_map(span_first_char)
}

fn span_first_char(span: &Span) -> Option<char> {
    if let Some(source) = span.raw_source(SourceFormat::Markdown) {
        return source.chars().next();
    }
    match span.style {
        InlineStyle::Link => {
            if span.link_target.is_some() {
                // `[text](url)` or the `<url>` autolink form.
                Some(if span.has_content() { '[' } else { '<' })
            } else {
                content_first_char(span)
            }
        }
        // A code span always emits at least its opening backtick.
        InlineStyle::Code => Some('`'),
        InlineStyle::Footnote => Some('['),
        InlineStyle::None => content_first_char(span),
        style => {
            if !span.has_content() {
                return None;
            }
            inline_tags(style).0.chars().next()
        }
    }
}

fn content_first_char(span: &Span) -> Option<char> {
    span.text
        .chars()
        .next()
        .or_else(|| first_emitted_char(&span.children))
}

/// Stand-ins for the whitespace in raw source, from a private use area of Unicode,
/// that keep the lines from being wrapped there.
const PROTECTED_SPACE: char = '\u{10FF20}';
const PROTECTED_TAB: char = '\u{10FF09}';
/// Marks the start of a line of raw source, which must not be escaped.
const PROTECTED_LINE: char = '\u{10FF0A}';

/// Prepares raw source for wrapping. See [`restore_source`].
fn protect_source(source: &str) -> String {
    let mut output = String::from(PROTECTED_LINE);
    for ch in source.chars() {
        match ch {
            ' ' => output.push(PROTECTED_SPACE),
            '\t' => output.push(PROTECTED_TAB),
            '\n' => {
                output.push('\n');
                output.push(PROTECTED_LINE);
            }
            ch => output.push(ch),
        }
    }
    // What comes after a line break is an ordinary line.
    if source.ends_with('\n') {
        output.pop();
    }
    output
}

/// Undoes [`protect_source`] in text that is ready to be written.
fn restore_source(text: &str) -> Cow<'_, str> {
    if !text.contains([PROTECTED_SPACE, PROTECTED_TAB, PROTECTED_LINE]) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.replace(PROTECTED_SPACE, " ")
            .replace(PROTECTED_TAB, "\t")
            .replace(PROTECTED_LINE, ""),
    )
}

fn render_spans_to_string(spans: &[Span]) -> std::io::Result<String> {
    let merged = merge_adjacent_spans(spans);
    let mut buffer = Vec::new();
    let mut state = LineState::new("");
    write_spans(&mut buffer, &merged, &mut state, None)?;
    Ok(String::from_utf8(buffer).expect("Rendered markdown should be valid UTF-8"))
}

/// Whether two adjacent sibling spans of this style can be folded into one
/// without changing the document's meaning.
///
/// Emphasis styles are idempotent — `~~a~~~~b~~` means the same as `~~ab~~` —
/// but Markdown cannot express two *adjacent* runs of the same delimiter: they
/// merge into a single, longer delimiter run (`~~~~`, `****`) that is no longer
/// a valid opener/closer, so the styling is lost on re-parse. Merging such
/// spans before serializing keeps the output round-trippable. Code spans and
/// links are excluded because concatenating them changes their meaning.
/// Writes an ATX heading. A heading ends with its line, so unlike other text it
/// is never wrapped, and a hard break inside it degrades to a space: anything
/// moved to a second line would leave the heading and become a block of its own.
fn write_heading<W: Write>(
    writer: &mut W,
    prefix: &str,
    marker: &str,
    spans: &[Span],
) -> std::io::Result<()> {
    let content = render_spans_to_string(spans)?
        .replace("\\\n", " ")
        .replace('\n', " ");
    writeln!(writer, "{}{} {}", prefix, marker, restore_source(&content))
}

fn write_wrapped_lines<W: Write>(
    writer: &mut W,
    first_prefix: &str,
    continuation_prefix: &str,
    content: &str,
) -> std::io::Result<()> {
    let mut wrote_line = false;

    for (idx, raw_line) in content.split('\n').enumerate() {
        let prefix_for_line = if idx == 0 {
            first_prefix
        } else {
            continuation_prefix
        };

        for line in wrap_single_line(raw_line, prefix_for_line, continuation_prefix) {
            if wrote_line {
                writeln!(writer)?;
            }
            writer.write_all(restore_source(&line).as_bytes())?;
            wrote_line = true;
        }
    }

    writeln!(writer)?;
    Ok(())
}

fn wrap_single_line(line: &str, first_prefix: &str, continuation_prefix: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current_line = String::new();
    current_line.push_str(first_prefix);

    let mut base_len = first_prefix.chars().count();
    let mut current_len = base_len;
    let mut pending_whitespace = String::new();
    // Whether the next non-whitespace token will be the first content on its line, in
    // which case a leading block-level marker must be escaped (only in block contexts;
    // heading text, for instance, cannot start a nested block).
    let mut at_line_content_start = true;

    let mut chars = line.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let is_space = ch.is_whitespace();
        let mut end = start + ch.len_utf8();
        while let Some(&(next_idx, next_ch)) = chars.peek() {
            if next_ch.is_whitespace() == is_space {
                chars.next();
                end = next_idx + next_ch.len_utf8();
            } else {
                break;
            }
        }

        let token = &line[start..end];

        if is_space {
            pending_whitespace.push_str(token);
            continue;
        }

        let pending_len = pending_whitespace.chars().count();
        let token_len = token.chars().count();

        // At the start of a line, a comment or tag may be the start of an HTML block.
        let is_raw_html = token
            .strip_prefix(PROTECTED_LINE)
            .is_some_and(|source| source.starts_with('<'));

        if current_len + pending_len + token_len > LINE_WIDTH
            && current_len > base_len
            && !is_raw_html
        {
            lines.push(current_line);
            current_line = String::new();
            current_line.push_str(continuation_prefix);
            base_len = continuation_prefix.chars().count();
            current_len = base_len;
            pending_whitespace.clear();
            at_line_content_start = true;
        } else {
            current_line.push_str(&pending_whitespace);
            current_len += pending_len;
            pending_whitespace.clear();
        }

        let rendered = if at_line_content_start {
            escape_block_start_token(token)
        } else {
            Cow::Borrowed(token)
        };
        current_line.push_str(&rendered);
        current_len += rendered.chars().count();
        at_line_content_start = false;
    }

    if !pending_whitespace.is_empty() {
        current_line.push_str(&pending_whitespace);
    }

    lines.push(current_line);
    lines
}

fn write_plain_text<W: Write>(
    writer: &mut W,
    text: &str,
    has_more_content: bool,
    state: &mut LineState<'_>,
) -> std::io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }

    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            let chunk = &text[start..idx];
            if !chunk.is_empty() {
                let escaped = escape_markdown_text(chunk, state.is_at_line_start(), false);
                state.write_chunk(writer, escaped.as_str())?;
            }
            state.write_chunk(writer, "\\")?;
            state.handle_newline(writer)?;
            start = idx + ch.len_utf8();
        }
    }

    if start < text.len() {
        let chunk = &text[start..];
        if !chunk.is_empty() {
            let is_final_chunk = !has_more_content;
            let escaped = escape_markdown_text(chunk, state.is_at_line_start(), is_final_chunk);
            state.write_chunk(writer, escaped.as_str())?;
        }
    }

    Ok(())
}

fn inline_tags(style: InlineStyle) -> (&'static str, &'static str) {
    match style {
        InlineStyle::None => ("", ""),
        InlineStyle::Bold => ("**", "**"),
        InlineStyle::Italic => ("_", "_"),
        InlineStyle::Highlight => ("<mark>", "</mark>"),
        InlineStyle::Underline => ("<u>", "</u>"),
        InlineStyle::Strike => ("~~", "~~"),
        _ => ("", ""),
    }
}

fn escape_markdown_text(text: &str, line_start: bool, is_final_chunk: bool) -> String {
    if text.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut escaped = String::with_capacity(text.len());
    let mut idx = 0;
    let mut at_line_start = line_start;

    while idx < chars.len() {
        let ch = chars[idx];
        if ch == ' ' {
            let mut run_end = idx;
            while run_end < chars.len() && chars[run_end] == ' ' {
                run_end += 1;
            }
            let run_len = run_end - idx;
            let is_leading = at_line_start;
            let is_trailing = run_end == chars.len();
            let encode_trailing = is_trailing && is_final_chunk;

            if run_len > 1 || is_leading || encode_trailing {
                for _ in 0..run_len {
                    escaped.push_str("&emsp14;");
                }
            } else {
                escaped.push(' ');
            }
            idx = run_end;
            at_line_start = false;
            continue;
        }

        match ch {
            // Characters that can start an inline construct anywhere on a line and so
            // must always be escaped: code spans, emphasis, links, strikethrough, table
            // cell separators, and the escape character itself. Block-level markers (`#`,
            // `-`, `+`, `>`, ordered-list numbers) are only meaningful at the start of a
            // line and are handled separately when wrapping, so they are intentionally left
            // untouched here.
            '\\' | '`' | '*' | '_' | '[' | ']' | '~' | '|' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '<' => escaped.push_str("&lt;"),
            '&' => escaped.push_str("&amp;"),
            '\u{2005}' => escaped.push_str("&emsp14;"),
            '\u{00A0}' => escaped.push_str("&nbsp;"),
            _ => escaped.push(ch),
        }

        idx += 1;
        at_line_start = false;
    }

    escaped
}

/// Escapes a token when it sits at the start of a (physical) output line and would
/// otherwise be parsed as a block-level construct.
///
/// `token` is a maximal run of non-whitespace characters, so a marker such as `#`,
/// `-`, or `1.` is always followed by whitespace or the end of the line — exactly the
/// condition under which Markdown treats it as a heading, list item, etc. Only the
/// minimum needed to neutralize the construct is inserted (e.g. `1.` -> `1\.`), and
/// tokens that merely *contain* these characters elsewhere (`use-cases`, `C#`, `->`)
/// are left untouched.
fn escape_block_start_token(token: &str) -> Cow<'_, str> {
    let bytes = token.as_bytes();
    let Some(&first) = bytes.first() else {
        return Cow::Borrowed(token);
    };

    match first {
        // ATX heading: one to six '#'. A token that is all '#' is followed by a space
        // or line end, which is what makes it a heading.
        b'#' if token.len() <= 6 && bytes.iter().all(|&b| b == b'#') => prepend_backslash(token),
        // Blockquote: the space after '>' is optional, so any leading '>' qualifies.
        b'>' => prepend_backslash(token),
        // Definition description: with definition lists enabled, a line opening
        // with a colon is a description marker and binds to the paragraph above
        // it. Neither the space after ':' nor any text before it is required —
        // `:`, `: x` and `:x` all qualify — so any leading colon is escaped.
        b':' => prepend_backslash(token),
        // Bullet list ('-'/'+'), thematic break ('---'), or setext underline: a run made
        // up only of dashes is ambiguous at line start, and escaping the leading dash
        // neutralizes every interpretation while preserving the exact dash count.
        b'-' if bytes.iter().all(|&b| b == b'-') => prepend_backslash(token),
        b'+' if token.len() == 1 => prepend_backslash(token),
        // Ordered list: digits (1-9 of them) followed by a single '.' or ')'.
        b'0'..=b'9' => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            if (1..=9).contains(&digits)
                && bytes.len() == digits + 1
                && matches!(bytes[digits], b'.' | b')')
            {
                let mut escaped = String::with_capacity(token.len() + 1);
                escaped.push_str(&token[..digits]);
                escaped.push('\\');
                escaped.push(bytes[digits] as char);
                Cow::Owned(escaped)
            } else {
                Cow::Borrowed(token)
            }
        }
        _ => Cow::Borrowed(token),
    }
}

fn prepend_backslash(token: &str) -> Cow<'_, str> {
    let mut escaped = String::with_capacity(token.len() + 1);
    escaped.push('\\');
    escaped.push_str(token);
    Cow::Owned(escaped)
}

fn escape_link_destination(dest: &str) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

    let mut escaped = String::with_capacity(dest.len());

    for byte in dest.bytes() {
        match byte {
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b':'
            | b'/'
            | b'?'
            | b'#'
            | b'@'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b'%'
            | b'['
            | b']' => escaped.push(byte as char),
            _ => {
                escaped.push('%');
                escaped.push(HEX_DIGITS[(byte >> 4) as usize] as char);
                escaped.push(HEX_DIGITS[(byte & 0x0F) as usize] as char);
            }
        }
    }

    escaped
}

fn write_code_span<W: Write>(
    writer: &mut W,
    span: &Span,
    state: &mut LineState<'_>,
) -> std::io::Result<()> {
    let mut content = String::new();
    collect_plain_text(span, &mut content);

    if content.contains('\r') {
        content = content.replace('\r', " ");
    }
    if content.contains('\n') {
        content = content.replace('\n', " ");
    }

    let delimiter_len = longest_backtick_sequence(&content) + 1;
    let delimiter = "`".repeat(delimiter_len.max(1));
    // CommonMark strips a single leading/trailing space from a code span, which
    // lets the content itself begin or end with a backtick without merging into
    // the delimiter. Pad whenever the content starts or ends with a space (so
    // that space is preserved) or a backtick (so `` `code` `` is not written as
    // ```` ```code``` ````, which would re-parse to `code`).
    let needs_padding = content.starts_with([' ', '`']) || content.ends_with([' ', '`']);

    state.ensure_prefix(writer)?;
    writer.write_all(delimiter.as_bytes())?;
    if needs_padding {
        writer.write_all(b" ")?;
    }
    writer.write_all(content.as_bytes())?;
    if needs_padding {
        writer.write_all(b" ")?;
    }
    writer.write_all(delimiter.as_bytes())?;
    state.mark_written();
    state.last_char = Some('`');
    Ok(())
}

fn collect_plain_text(span: &Span, buffer: &mut String) {
    if !span.text.is_empty() {
        buffer.push_str(&span.text);
    }
    for child in &span.children {
        collect_plain_text(child, buffer);
    }
}

fn longest_backtick_sequence(text: &str) -> usize {
    let mut max = 0;
    let mut current = 0;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            if current > max {
                max = current;
            }
        } else {
            current = 0;
        }
    }
    max
}

struct LineState<'a> {
    continuation_prefix: &'a str,
    at_line_start: bool,
    // Last character emitted to the output, used to choose context-sensitive
    // emphasis delimiters (see `italic_tags`).
    last_char: Option<char>,
}

impl<'a> LineState<'a> {
    fn new(continuation_prefix: &'a str) -> Self {
        Self {
            continuation_prefix,
            // Treat the very first chunk as the start of a line so leading
            // whitespace is encoded the same way as whitespace after a hard
            // break.
            at_line_start: true,
            last_char: None,
        }
    }

    fn write_chunk<W: Write>(&mut self, writer: &mut W, chunk: &str) -> std::io::Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.ensure_prefix(writer)?;
        writer.write_all(chunk.as_bytes())?;
        self.at_line_start = false;
        self.last_char = chunk.chars().next_back();
        Ok(())
    }

    fn ensure_prefix<W: Write>(&mut self, writer: &mut W) -> std::io::Result<()> {
        if self.at_line_start {
            if !self.continuation_prefix.is_empty() {
                writer.write_all(self.continuation_prefix.as_bytes())?;
            }
            self.at_line_start = false;
        }
        Ok(())
    }

    fn is_at_line_start(&self) -> bool {
        self.at_line_start
    }

    fn handle_newline<W: Write>(&mut self, writer: &mut W) -> std::io::Result<()> {
        writer.write_all(b"\n")?;
        self.at_line_start = true;
        self.last_char = Some('\n');
        Ok(())
    }

    fn mark_written(&mut self) {
        self.at_line_start = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ftml, test_helpers::*};
    use std::io::Cursor;

    #[test]
    fn test_parse_simple_paragraph() {
        let input = "Hello **world**!";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p_(vec![span("Hello "), b__("world"), span("!")])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_header() {
        let input = "# Heading level 1";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![h1_("Heading level 1")]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_unordered_list() {
        let input = "- First\n- Second";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![ul_(vec![
            li_(vec![p__("First")]),
            li_(vec![p__("Second")]),
        ])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_list_mixing_plain_and_task_items_splits_it() {
        // A document has no list that mixes plain and task items, so a Markdown
        // list that does is cut into one paragraph per run of same-kind items,
        // keeping every item as the kind the author wrote it. (The plain items
        // ahead of the first marker used to be dropped entirely.)
        let input = "- plain before\n- [x] done\n- [ ] open\n- plain after\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = ftml! {
            ul { li { p { "plain before" } } }
            checklist {
                done { "done" }
                todo { "open" }
            }
            ul { li { p { "plain after" } } }
        };
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_ordered_list_mixing_plain_and_task_items_splits_it() {
        // The plain runs of an ordered list stay ordered across the split.
        let input = "1. one\n2. [ ] two\n3. three\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = ftml! {
            ol { li { p { "one" } } }
            checklist { todo { "two" } }
            ol { li { p { "three" } } }
        };
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_task_marker_only_claims_its_own_list() {
        // A marker says what its *item* is; it does not reach the list around
        // it, whose other items stay plain.
        let input = "- outer\n  - [ ] inner\n- outer two\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![ul_(vec![
            li_(vec![
                p__("outer"),
                Paragraph::new_checklist().with_checklist_items(vec![
                    ChecklistItem::new(false).with_content(vec![Span::new_text("inner")])
                ]),
            ]),
            li_(vec![p__("outer two")]),
        ])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_plain_list_nested_under_task_item() {
        // Below a task item the split has nowhere to go: a checklist item's
        // children are checklist items, so a nested plain list joins as
        // unchecked children instead of being dropped.
        let input = "- [x] Parent\n  - plain child\n  - [ ] task child\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![Paragraph::new_checklist().with_checklist_items(vec![
            ChecklistItem::new(true)
                .with_content(vec![Span::new_text("Parent")])
                .with_children(vec![
                    ChecklistItem::new(false).with_content(vec![Span::new_text("plain child")]),
                    ChecklistItem::new(false).with_content(vec![Span::new_text("task child")]),
                ]),
        ])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_mark_highlight() {
        let input = "A <mark>highlighted</mark> word";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p_(vec![
            span("A "),
            mark__("highlighted"),
            span(" word"),
        ])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_underline() {
        let input = "A <u>styled</u> word";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p_(vec![span("A "), u__("styled"), span(" word")])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_del_strike() {
        let input = "A <del>struck</del> word";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p_(vec![span("A "), s__("struck"), span(" word")])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_empty_paragraph_between_blocks() {
        // pulldown-cmark collapses runs of blank lines and emits no event for
        // them, but an empty paragraph the author left between two blocks must
        // survive so documents round-trip (see `write`, which serializes empty
        // paragraphs as blank lines).
        let input = "A\n\n\n\nB";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p__("A"), p_(vec![]), p__("B")]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_parse_multiple_empty_paragraphs() {
        let input = "A\n\n\n\n\n\nB";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![p__("A"), p_(vec![]), p_(vec![]), p__("B")]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_single_blank_line_is_not_an_empty_paragraph() {
        // Ordinary paragraph spacing (one blank line, two newlines) must never
        // introduce an empty paragraph.
        let input = "A\n\nB";
        let parsed = parse(Cursor::new(input)).unwrap();
        assert_eq!(parsed, doc(vec![p__("A"), p__("B")]));
    }

    #[test]
    fn test_empty_paragraph_after_list() {
        // pulldown-cmark folds trailing blank lines into the preceding list's
        // source range, so counting must be anchored to the last content event,
        // not the block's end offset.
        let input = "- a\n- b\n\n\n\nafter";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![
            ul_(vec![li_(vec![p__("a")]), li_(vec![p__("b")])]),
            p_(vec![]),
            p__("after"),
        ]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_leading_blank_lines_do_not_create_empty_paragraphs() {
        // There is no preceding block to separate from, and `write` does not
        // preserve leading spacing, so reconstructing here would be unstable.
        let input = "\n\n\n\nA";
        let parsed = parse(Cursor::new(input)).unwrap();
        assert_eq!(parsed, doc(vec![p__("A")]));
    }

    #[test]
    fn test_empty_paragraph_round_trips() {
        let input = "A\n\n\n\nB\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), input);
    }

    #[test]
    fn test_link_reference_definitions_are_not_empty_paragraphs() {
        // Link reference definitions occupy source lines but pulldown-cmark
        // consumes them without emitting any event, so their newlines must not
        // be counted as blank-line separators — otherwise the ordinary spacing
        // around them would fabricate empty paragraphs.
        let input = "A\n\n[x]: http://example.com\n[y]: http://example.org\n\nB";
        let parsed = parse(Cursor::new(input)).unwrap();
        assert_eq!(parsed, doc(vec![p__("A"), p__("B")]));
    }

    #[test]
    fn test_link_defs_and_comment_between_paragraphs_are_not_empty_paragraphs() {
        // Mirrors a real fixture (progit1-de): two link definitions and an HTML
        // comment sit between two paragraphs, each separated by a single blank
        // line. None of that is an authored empty paragraph.
        let input = "A\n\n[gldpg]: http://example.com/a\n[gltoc]: http://example.com/b\n\n<!--comment-->\n\nB";
        let parsed = parse(Cursor::new(input)).unwrap();
        assert_eq!(parsed, doc(vec![p__("A"), p__("B")]));
    }

    #[test]
    fn test_simple_paragraph() {
        let mut output = Vec::new();
        let doc = doc(vec![p__("Hello world!")]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "Hello world!\n");
    }

    #[test]
    fn test_header() {
        let mut output = Vec::new();
        let doc = doc(vec![h1_("Main Header")]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "# Main Header\n");
    }

    #[test]
    fn test_bold_text() {
        let mut output = Vec::new();
        let doc = doc(vec![p_(vec![
            span("This is "),
            b__("bold"),
            span(" text."),
        ])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "This is **bold** text.\n");
    }

    #[test]
    fn test_italic_text() {
        let mut output = Vec::new();
        let doc = doc(vec![p_(vec![
            span("This is "),
            i__("italic"),
            span(" text."),
        ])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "This is _italic_ text.\n");
    }

    fn write_to_string(document: &Document) -> String {
        let mut output = Vec::new();
        write(&mut output, document).unwrap();
        String::from_utf8(output).unwrap()
    }

    /// `_` emphasis is not recognised intraword by CommonMark/GFM, so italic
    /// text glued to surrounding word characters must be emitted with `*`.
    #[test]
    fn test_italic_intraword_uses_asterisk() {
        // A word character before the italic run.
        let before = doc(vec![p_(vec![
            span("das "),
            i__("durch"),
            span("gestrichene"),
        ])]);
        assert_eq!(write_to_string(&before), "das *durch*gestrichene\n");

        // A word character after the italic run.
        let after = doc(vec![p_(vec![i__("durch"), span("gestrichen")])]);
        assert_eq!(write_to_string(&after), "*durch*gestrichen\n");
    }

    /// Italic delimited by punctuation/quotes/whitespace keeps the `_` form,
    /// which stays unambiguous when directly nested with bold.
    #[test]
    fn test_italic_uses_underscore_at_boundaries() {
        // Between typographic quotes (Unicode punctuation).
        let quoted = doc(vec![p_(vec![span("“"), i__("Duce"), span("”")])]);
        assert_eq!(write_to_string(&quoted), "“_Duce_”\n");

        // Bold wrapping italic must not collapse to `***…***` (which re-parses
        // with the emphasis nesting flipped).
        let nested = doc(vec![p_(vec![b_(vec![i__("foo")])])]);
        assert_eq!(write_to_string(&nested), "**_foo_**\n");
    }

    /// Rich-text editors store per-character styles and may rebuild a document
    /// as two adjacent same-style spans (e.g. `Strike{Bold{durch}}` next to
    /// `Strike{gestrichen}`) rather than one span wrapping both. Serializing
    /// those verbatim yields a colliding `~~…~~~~…~~` delimiter run that no
    /// longer re-parses, so the writer must merge them first.
    #[test]
    fn test_adjacent_same_style_spans_merge() {
        let document = doc(vec![p_(vec![
            s_(vec![b__("durch")]),
            s__("gestrichen"),
            span("."),
        ])]);
        let rendered = write_to_string(&document);
        assert_eq!(rendered, "~~**durch**gestrichen~~.\n");

        // The rendered Markdown must re-parse to the same structure it renders.
        let reparsed = parse(Cursor::new(&rendered)).unwrap();
        assert_eq!(write_to_string(&reparsed), rendered);

        // Two adjacent bold spans would otherwise emit `**a****b**`.
        let bold = doc(vec![p_(vec![b__("a"), b__("b")])]);
        assert_eq!(write_to_string(&bold), "**ab**\n");
    }

    /// The reported case: strikethrough wrapping bold/italic followed by text
    /// must survive a Markdown round-trip.
    #[test]
    fn test_strikethrough_emphasis_roundtrips() {
        for input in [
            "~~**durch**gestrichen~~",
            "~~*durch*gestrichen~~",
            "das *durch*gestrichene Wort",
        ] {
            let parsed = parse(Cursor::new(input)).unwrap();
            let rendered = write_to_string(&parsed);
            let reparsed = parse(Cursor::new(&rendered)).unwrap();
            assert_eq!(
                parsed, reparsed,
                "round-trip changed the document for {input:?} (rendered as {rendered:?})",
            );
        }
    }

    #[test]
    fn test_parse_thematic_break_is_horizontal_rule() {
        for input in ["A\n\n---\n\nB", "A\n\n***\n\nB", "A\n\n___\n\nB"] {
            let parsed = parse(Cursor::new(input)).unwrap();
            let expected = doc(vec![p__("A"), Paragraph::new_horizontal_rule(), p__("B")]);
            assert_eq!(parsed, expected, "input: {input:?}");
        }
    }

    #[test]
    fn test_write_horizontal_rule() {
        let document = doc(vec![p__("A"), Paragraph::new_horizontal_rule(), p__("B")]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "A\n\n---\n\nB\n");
    }

    #[test]
    fn test_horizontal_rule_round_trips() {
        let document = doc(vec![
            h1_("Title"),
            p__("A"),
            Paragraph::new_horizontal_rule(),
            p__("B"),
        ]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        let reparsed = parse(Cursor::new(&rendered)).unwrap();
        assert_eq!(reparsed, document, "rendered as {rendered:?}");
    }

    #[test]
    fn test_parse_definition_list() {
        let input = "Apple\n: Pomaceous fruit\n: An American company\n\nOrange\n: Citrus fruit\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let expected = doc(vec![dl_(vec![
            di_(
                vec![spans("Apple")],
                vec![p__("Pomaceous fruit"), p__("An American company")],
            ),
            di_(vec![spans("Orange")], vec![p__("Citrus fruit")]),
        ])]);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn test_write_definition_list() {
        let document = doc(vec![dl_(vec![
            di_(
                vec![spans("Apple")],
                vec![p__("Pomaceous fruit"), p__("An American company")],
            ),
            di_(vec![spans("Orange")], vec![p__("Citrus fruit")]),
        ])]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        // An item's definition is one description, so only its first block
        // carries the `: ` marker; later blocks are indented beneath it.
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "Apple\n: Pomaceous fruit\n  \n  An American company\n\nOrange\n: Citrus fruit\n"
        );
    }

    #[test]
    fn test_definition_list_round_trips() {
        // These are the canonical shapes the writer emits, so they must survive
        // a round-trip byte for byte.
        for input in [
            "Term\n: Definition\n",
            "Coffee\n: Black hot drink\n\nMilk\n: White cold drink\n",
            "Apple\n: Pomaceous fruit\n  \n  An American company\n",
            "Term\n: intro\n  \n  - one\n  - two\n",
        ] {
            let parsed = parse(Cursor::new(input)).unwrap();
            let mut output = Vec::new();
            write(&mut output, &parsed).unwrap();
            let rendered = String::from_utf8(output).unwrap();
            assert_eq!(rendered, input, "round-trip changed the document");
            let reparsed = parse(Cursor::new(&rendered)).unwrap();
            assert_eq!(reparsed, parsed, "reparse differed for {input:?}");
        }
    }

    #[test]
    fn test_definition_list_multiple_markers_normalize_to_one_description() {
        // Several `: ` markers under one term parse into a single definition of
        // several blocks, so they are rewritten into the canonical indented
        // form. The document is unchanged, only its spelling.
        let input = "Apple\n: Pomaceous fruit\n: An American company\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(
            rendered,
            "Apple\n: Pomaceous fruit\n  \n  An American company\n"
        );
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), parsed);
    }

    #[test]
    fn test_paragraph_starting_with_a_colon_is_not_read_as_a_definition() {
        // With definition lists enabled a line opening with a colon is a
        // description marker that binds to the paragraph above it, so an
        // ordinary paragraph beginning with one has to be escaped or the pair
        // comes back as a definition list.
        for text in [": x", ":x", "::x", ":", ":smile: hi"] {
            let document = doc(vec![p__("hello"), p__(text)]);
            let mut output = Vec::new();
            write(&mut output, &document).unwrap();
            let rendered = String::from_utf8(output).unwrap();
            assert_eq!(
                parse(Cursor::new(&rendered)).unwrap(),
                document,
                "paragraph {text:?} rendered as {rendered:?}"
            );
        }
    }

    #[test]
    fn test_term_less_definition_does_not_capture_the_paragraph_above() {
        // A description with no term of its own — reachable from HTML as a
        // stray `<dd>` — has no Markdown spelling, so the list itself degrades
        // to a paragraph. What must not happen is the paragraph above being
        // swallowed as the missing term.
        let document = doc(vec![p__("hello"), dl_(vec![di_(vec![], vec![p__("x")])])]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "hello\n\n<!-- -->\n\n: x\n");

        let reparsed = parse(Cursor::new(&rendered)).unwrap();
        assert_eq!(
            reparsed,
            doc(vec![p__("hello"), p__(": x")]),
            "the preceding paragraph must survive"
        );

        // The degradation converges: re-rendering keeps both paragraphs.
        let mut output = Vec::new();
        write(&mut output, &reparsed).unwrap();
        let rerendered = String::from_utf8(output).unwrap();
        assert_eq!(parse(Cursor::new(&rerendered)).unwrap(), reparsed);
    }

    #[test]
    fn test_adjacent_definition_lists_stay_separate() {
        // A blank line separates items *within* a list, so two lists written
        // back to back would fuse into one on re-import.
        let document = doc(vec![
            dl_(vec![di_(vec![spans("A")], vec![p__("1")])]),
            dl_(vec![di_(vec![spans("B")], vec![p__("2")])]),
        ]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "A\n: 1\n\n<!-- -->\n\nB\n: 2\n");

        let reparsed = parse(Cursor::new(&rendered)).unwrap();
        assert_eq!(reparsed, document, "the two lists merged");

        // And the separated form is a fixed point.
        let mut output = Vec::new();
        write(&mut output, &reparsed).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), rendered);
    }

    #[test]
    fn test_three_adjacent_definition_lists_stay_separate() {
        let document = doc(vec![
            dl_(vec![di_(vec![spans("A")], vec![p__("1")])]),
            dl_(vec![di_(vec![spans("B")], vec![p__("2")])]),
            dl_(vec![di_(vec![spans("C")], vec![p__("3")])]),
        ]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), document);
    }

    #[test]
    fn test_adjacent_definition_lists_stay_separate_when_nested() {
        // Blockquotes and list items write their children through their own
        // loops, so the separator has to reach those too.
        let lists = vec![
            dl_(vec![di_(vec![spans("A")], vec![p__("1")])]),
            dl_(vec![di_(vec![spans("B")], vec![p__("2")])]),
        ];

        let quoted = doc(vec![quote_(lists.clone())]);
        let mut output = Vec::new();
        write(&mut output, &quoted).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "> A\n> : 1\n> \n> <!-- -->\n> \n> B\n> : 2\n");
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), quoted);

        let in_item = doc(vec![ul_(vec![lists])]);
        let mut output = Vec::new();
        write(&mut output, &in_item).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "- A\n  : 1\n  \n  <!-- -->\n  \n  B\n  : 2\n");
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), in_item);
    }

    #[test]
    fn test_definition_lists_split_by_a_paragraph_need_no_separator() {
        // Anything between the two lists already breaks the adjacency.
        let document = doc(vec![
            dl_(vec![di_(vec![spans("A")], vec![p__("1")])]),
            p__("between"),
            dl_(vec![di_(vec![spans("B")], vec![p__("2")])]),
        ]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "A\n: 1\n\nbetween\n\nB\n: 2\n");
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), document);
    }

    #[test]
    fn test_definition_list_with_a_term_needs_no_separator() {
        // The separator is only for the term-less case; an ordinary list must
        // not be cluttered with it.
        let document = doc(vec![
            p__("hello"),
            dl_(vec![di_(vec![spans("Apple")], vec![p__("fruit")])]),
        ]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "hello\n\nApple\n: fruit\n");
        assert_eq!(parse(Cursor::new(&rendered)).unwrap(), document);
    }

    #[test]
    fn test_definition_list_terms_merge_on_a_markdown_round_trip() {
        // Known dialect limitation, not a tdoc one: pulldown-cmark has no syntax
        // for several terms sharing one definition (no case in its definition
        // list spec emits consecutive `<dt>`s), so terms written on their own
        // lines come back as a single term. HTML keeps them apart.
        let document = doc(vec![dl_(vec![di_(
            vec![spans("Beta"), spans("Gamma")],
            vec![p__("Two greek letters")],
        )])]);
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert_eq!(rendered, "Beta\nGamma\n: Two greek letters\n");

        let reparsed = parse(Cursor::new(&rendered)).unwrap();
        assert_eq!(
            reparsed,
            doc(vec![dl_(vec![di_(
                vec![spans("Beta Gamma")],
                vec![p__("Two greek letters")],
            )])]),
        );
    }

    #[test]
    fn test_definition_list_escapes_block_markers_in_terms() {
        // A term begins a line in block context, so a leading list, heading,
        // quote or thematic-break marker has to be escaped — otherwise the term
        // reparses as that block and the definition list falls apart.
        for term in ["- Apple", "# Apple", "1. Apple", "> Apple", "---"] {
            let document = doc(vec![dl_(vec![di_(vec![spans(term)], vec![p__("def")])])]);
            let mut output = Vec::new();
            write(&mut output, &document).unwrap();
            let rendered = String::from_utf8(output).unwrap();
            assert_eq!(
                parse(Cursor::new(&rendered)).unwrap(),
                document,
                "term {term:?} rendered as {rendered:?}"
            );
        }
    }

    #[test]
    fn test_quote() {
        let mut output = Vec::new();
        let doc = doc(vec![quote_(vec![p__("This is quoted.")])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "> This is quoted.\n");
    }

    #[test]
    fn test_unordered_list() {
        let mut output = Vec::new();
        let doc = doc(vec![ul_(vec![
            li_(vec![p__("First item")]),
            li_(vec![p__("Second item")]),
        ])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "- First item\n- Second item\n");
    }

    #[test]
    fn test_ordered_list() {
        let mut output = Vec::new();
        let doc = doc(vec![ol_(vec![
            li_(vec![p__("First item")]),
            li_(vec![p__("Second item")]),
        ])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "1. First item\n2. Second item\n");
    }

    #[test]
    fn test_code() {
        let mut output = Vec::new();
        let doc = doc(vec![p_(vec![
            span("Use "),
            code__("println!()"),
            span(" for output."),
        ])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "Use `println!()` for output.\n");
    }

    #[test]
    fn test_line_break() {
        let mut output = Vec::new();
        let doc = doc(vec![p_(vec![span("Line one\n"), span("Line two")])]);

        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(result, "Line one\\\nLine two\n");
    }

    #[test]
    fn test_parse_markdown_link() {
        let input = "See [docs](https://example.com)";
        let parsed = parse(Cursor::new(input)).unwrap();

        assert_eq!(parsed.paragraphs.len(), 1);
        let paragraph = &parsed.paragraphs[0];
        assert_eq!(paragraph.content().len(), 2);
        assert_eq!(paragraph.content()[0].text, "See ");

        let link_span = &paragraph.content()[1];
        assert_eq!(link_span.style, InlineStyle::Link);
        assert_eq!(
            link_span.link_target.as_deref(),
            Some("https://example.com")
        );
        assert_eq!(link_span.children.len(), 1);
        assert_eq!(link_span.children[0].text, "docs");
    }

    #[test]
    fn test_parse_markdown_link_without_description() {
        let input = "[https://example.com](https://example.com)";
        let parsed = parse(Cursor::new(input)).unwrap();

        assert_eq!(parsed.paragraphs.len(), 1);
        let paragraph = &parsed.paragraphs[0];
        assert_eq!(paragraph.content().len(), 1);

        let link_span = &paragraph.content()[0];
        assert_eq!(link_span.style, InlineStyle::Link);
        assert_eq!(
            link_span.link_target.as_deref(),
            Some("https://example.com")
        );
        assert!(link_span.children.is_empty());
        assert!(link_span.text.is_empty());
    }

    #[test]
    fn test_write_markdown_links() {
        let doc = doc(vec![p_(vec![
            span("See "),
            link_text__("https://example.com/docs", "docs"),
            span(" and "),
            link__("https://example.com/quick"),
        ])]);

        let mut output = Vec::new();
        write(&mut output, &doc).unwrap();
        let result = String::from_utf8(output).unwrap();

        assert_eq!(
            result,
            "See [docs](https://example.com/docs) and <https://example.com/quick>\n"
        );
    }

    #[test]
    fn test_nested_lists_roundtrip_inside_quote() {
        let inner_list = ol_(vec![
            li_(vec![p__("One")]),
            li_(vec![p__("Two")]),
            li_(vec![p__("Three")]),
        ]);

        let quoted_list = quote_(vec![ul_(vec![
            li_(vec![p__("Text inside quote list")]),
            li_(vec![inner_list]),
        ])]);

        let doc = doc(vec![quoted_list]);

        let mut markdown = Vec::new();
        write(&mut markdown, &doc).unwrap();

        let reparsed = parse(Cursor::new(markdown.as_slice())).unwrap();
        assert_eq!(reparsed, doc);
    }

    #[test]
    fn test_whitespace_edge_in_span() {
        fn r(s: &str) -> Document {
            parse(Cursor::new(s)).unwrap()
        }
        fn w(d: Document) -> String {
            let mut output = Vec::new();
            write(&mut output, &d).unwrap();
            String::from_utf8(output).unwrap()
        }
        assert_eq!(
            w(ftml! { p { link { "yadayada" "Hier kommt ein Test! " } } }),
            "[Hier kommt ein Test!&emsp14;](yadayada)\n",
        );

        assert_eq!(
            r("[Hier kommt ein Test!&emsp14;](yadayada)\n"),
            ftml! { p { link { "yadayada" "Hier kommt ein Test! " } } },
        );

        // with newline
        assert_eq!(
            r("[Hier kommt ein Test!\n](yadayada)\n"),
            ftml! { p { link { "yadayada" "Hier kommt ein Test! " } } },
        );
    }

    #[test]
    fn test_write_whitespace_edge_in_span_with_wrapping() {
        fn w(d: Document) -> String {
            let mut output = Vec::new();
            write(&mut output, &d).unwrap();
            String::from_utf8(output).unwrap()
        }
        let word = format!("{} ", "A".repeat(LINE_WIDTH - 11));
        assert_eq!(
            w(ftml! { p { link { "TARGET" word } " BBBB"} }),
            "[AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA ](TARGET)\nBBBB\n",
        );
    }

    #[test]
    fn test_parse_whitespace_edge_in_span_with_wrapping() {
        fn r(s: &str) -> Document {
            parse(Cursor::new(s)).unwrap()
        }

        let word = format!("{} ", "A".repeat(LINE_WIDTH - 11));
        assert_eq!(
            r("[AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA ](TARGET)\nBBBB\n"),
            ftml! { p { link { "TARGET" word } " BBBB"} },
        );
    }

    fn write_doc(doc: &Document) -> String {
        let mut output = Vec::new();
        write(&mut output, doc).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn test_inline_punctuation_is_not_escaped() {
        // Parentheses, hyphens, braces, and standalone block markers that sit in the
        // middle of a line carry no special meaning and must be left alone.
        let doc = doc(vec![p__(
            "Pre-release (build #5) costs $3 — a > b {ok} for C# users.",
        )]);
        assert_eq!(
            write_doc(&doc),
            "Pre-release (build #5) costs $3 — a > b {ok} for C# users.\n",
        );
    }

    #[test]
    fn test_inline_constructs_are_still_escaped() {
        // Code spans, emphasis, links, strikethrough, and table-cell separators can
        // begin anywhere, so their markers are always escaped in plain text.
        let doc = doc(vec![p__("a*b_c`d[e]f~g|h and \\i")]);
        assert_eq!(write_doc(&doc), "a\\*b\\_c\\`d\\[e\\]f\\~g\\|h and \\\\i\n");
    }

    #[test]
    fn test_block_markers_escaped_only_at_line_start() {
        let cases = [
            ("- not a bullet", "\\- not a bullet"),
            ("+ not a bullet", "\\+ not a bullet"),
            ("# not a heading", "\\# not a heading"),
            ("> not a quote", "\\> not a quote"),
            ("1. not a list", "1\\. not a list"),
            ("10) not a list", "10\\) not a list"),
            // Seven or more '#' is not a valid ATX heading, so it stays literal.
            ("####### still text", "####### still text"),
            // Tokens that merely contain a marker are untouched.
            ("-> arrow", "-> arrow"),
            ("C# is fine", "C# is fine"),
            ("1.5 release", "1.5 release"),
        ];
        for (input, expected) in cases {
            let doc = doc(vec![p__(input)]);
            assert_eq!(write_doc(&doc), format!("{expected}\n"), "input: {input:?}");
        }
    }

    #[test]
    fn test_block_markers_roundtrip() {
        // Whatever escaping we emit must re-import to the exact same document.
        for text in [
            "- not a bullet",
            "# not a heading",
            "> not a quote",
            "1. not a list",
            "---",
            "----",
            "use-cases and (parentheses) survive",
        ] {
            let original = doc(vec![p__(text)]);
            let rendered = write_doc(&original);
            let reparsed = parse(Cursor::new(&rendered)).unwrap();
            assert_eq!(
                reparsed, original,
                "text: {text:?} rendered as {rendered:?}"
            );
        }
    }

    #[test]
    fn test_parse_gfm_table() {
        let input = "| Name | Age |\n|---|---|\n| Alice | 30 |\n| Bob | 25 |\n";
        let parsed = parse(Cursor::new(input)).unwrap();

        assert_eq!(parsed.paragraphs.len(), 1);
        let table = &parsed.paragraphs[0];
        assert_eq!(table.paragraph_type(), ParagraphType::Table);

        let rows = table.rows();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].cells.iter().all(|cell| cell.is_header));
        assert_eq!(rows[0].cells[0].content[0].text, "Name");
        assert_eq!(rows[1].cells[0].content[0].text, "Alice");
        assert_eq!(rows[2].cells[1].content[0].text, "25");
    }

    #[test]
    fn test_write_gfm_table_roundtrip() {
        let input = "| Name | Age |\n|---|---|\n| Alice | 30 |\n| Bob | 25 |\n";
        let parsed = parse(Cursor::new(input)).unwrap();

        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        let result = String::from_utf8(output).unwrap();

        let reparsed = parse(Cursor::new(result.as_bytes())).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn test_parse_code_block_no_trailing_newline() {
        let input = "```\nhello\nworld\n```";
        let parsed = parse(Cursor::new(input)).unwrap();
        assert_eq!(parsed.paragraphs.len(), 1);
        if let crate::Paragraph::CodeBlock { content, .. } = &parsed.paragraphs[0] {
            assert_eq!(content.len(), 1);
            // Trailing newline from pulldown_cmark should be stripped
            assert_eq!(content[0].text, "hello\nworld");
        } else {
            panic!("Expected code block");
        }
    }

    #[test]
    fn test_code_block_writes_single_trailing_newline() {
        // A code block is a paragraph like any other and must end with exactly
        // one newline; the inter-paragraph blank line is added by the caller.
        let mut output = Vec::new();
        write(&mut output, &doc(vec![code_block__("code")])).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "```\ncode\n```\n");
    }

    #[test]
    fn test_code_block_between_paragraphs_round_trips() {
        let input = "before\n\n```\ncode\n```\n\nafter\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), input);
    }

    #[test]
    fn test_code_span_containing_backticks_round_trips() {
        // A code span whose content begins or ends with a backtick must be
        // space-padded so it does not merge with its delimiter: `` `code` ``
        // (content "`code`") must not degrade to ```code``` (content "code").
        let input = "Type `` `code` `` here\n";
        let parsed = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), input);
    }

    #[test]
    fn test_code_span_with_backtick_content_is_preserved() {
        // Guards against silent content corruption: the code-span content must
        // survive a write/re-parse cycle unchanged.
        let parsed = parse(Cursor::new("`` `code` ``")).unwrap();
        let mut output = Vec::new();
        write(&mut output, &parsed).unwrap();
        let reparsed = parse(Cursor::new(String::from_utf8(output).unwrap())).unwrap();
        assert_eq!(reparsed, parsed);
    }
}
