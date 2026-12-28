//! Parse and emit HTML.
//!
//! Unlike [`crate::ftml`], which flattens tables to paragraphs, [`write`]
//! emits real `<table>` markup so HTML output retains the tabular structure.
//! The two writers share the inline rendering logic; only table handling
//! differs.

mod alerts;
pub mod gockl;
mod locked;
mod splice;
mod split;

use crate::footnotes;
use crate::ftml::writer::{
    alert_class, alert_colors, footnote_label, ALERT_CLASS, FOOTNOTE_CLASS, FOOTNOTE_ID,
    FOOTNOTE_LABEL_CLASS, FOOTNOTE_REFERENCE_CLASS,
};
use crate::ftml::Writer;
use crate::source::{Inner, SourceBlock, SourceDocument, SourceItem};
use crate::{
    AlertKind, ChecklistItem, DefinitionItem, Document, InlineStyle, Paragraph, ParagraphType,
    SourceFormat, Span, TableCell, TableRow,
};
use gockl::{EmptyElementToken, StartElementToken, Token, Tokenizer, TokenizerError};
use html_escape::decode_html_entities;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::ops::Range;
use std::rc::Rc;
use thiserror::Error;

const LINE_BREAK_ELEMENT_NAME: &str = "br";

type ParagraphNode = Rc<RefCell<ParagraphBuilder>>;

struct SpanOutcome {
    span: Span,
    had_visible_text: bool,
}

/// Parses a snippet of HTML into a [`Document`](crate::Document).
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::html;
///
/// let html = Cursor::new("<p>Hello</p>");
/// let document = html::parse(html).unwrap();
/// assert_eq!(document.paragraphs.len(), 1);
/// ```
pub fn parse<R: Read>(mut reader: R) -> crate::Result<Document> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;

    let (paragraphs, _) = Parser::new(&input).parse().map_err(Box::new)?;
    Ok(Document {
        metadata: None,
        paragraphs,
    })
}

/// Parses HTML, but keeps the source around, so that [`write_spliced`] can save an
/// edited version of the document without touching the rest of the file.
///
/// Other than [`parse`], this also reads images. The document model has no
/// equivalent for them, so they look like a link with the alternative text, but
/// carry their source (see [`Span::raw`]).
pub fn parse_with_source<R: Read>(reader: R) -> crate::Result<SourceDocument> {
    parse_source(reader, false)
}

/// Like [`parse_with_source`], but blocks with the attribute `contenteditable="false"`
/// can't be edited: each of them is a single paragraph, which carries the source of the
/// whole element (see [`Paragraph::is_locked`]). It can be moved or removed.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::html;
///
/// let source = "<p>Hello</p>\n<div contenteditable=\"false\"><h1>A</h1><p>B</p></div>\n";
/// let original = html::parse_with_locked_blocks(Cursor::new(source)).unwrap();
/// let paragraphs = &original.document().paragraphs;
/// assert_eq!(paragraphs.len(), 2);
/// assert!(paragraphs[1].is_locked());
/// ```
pub fn parse_with_locked_blocks<R: Read>(reader: R) -> crate::Result<SourceDocument> {
    parse_source(reader, true)
}

fn parse_source<R: Read>(mut reader: R, locks_blocks: bool) -> crate::Result<SourceDocument> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;

    let mut parser = Parser::new(&input);
    parser.reads_images = true;
    parser.locks_blocks = locks_blocks;
    let (paragraphs, blocks) = parser.parse().map_err(Box::new)?;
    let document = Document {
        metadata: None,
        paragraphs,
    };
    Ok(SourceDocument::new(input, 0, document, blocks))
}

/// Writes `document`, an edited version of `original`, to a file in the format it
/// was read from: everything that was not edited is copied from the source.
///
/// This goes for the head of the page, scripts, comments and all elements the
/// document model has no equivalent for. When a paragraph, list item or quote is
/// edited, its tags and their attributes stay the same.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use tdoc::{html, Span};
///
/// let source = "<body class=\"a\">\n<div><p id=\"b\">Hello</p></div>\n</body>\n";
/// let original = html::parse_with_source(Cursor::new(source)).unwrap();
///
/// let mut document = original.document().clone();
/// document.paragraphs[0].content_mut().push(Span::new_text(" World"));
///
/// let mut output = Vec::new();
/// html::write_spliced(&mut output, &original, &document).unwrap();
/// assert_eq!(
///     String::from_utf8(output).unwrap(),
///     "<body class=\"a\">\n<div><p id=\"b\">Hello World</p></div>\n</body>\n"
/// );
/// ```
pub fn write_spliced<W: Write>(
    writer: &mut W,
    original: &SourceDocument,
    document: &Document,
) -> std::io::Result<()> {
    if original.source().trim().is_empty() {
        return write_document(writer, document);
    }
    writer.write_all(splice::splice(original, &document.paragraphs)?.as_bytes())
}

struct Parser<'a> {
    tokenizer: Tokenizer<'a>,
    document: Vec<ParagraphNode>,
    breadcrumbs: Vec<ParagraphNode>,
    list_item_level: usize,
    skip_stack: Vec<String>,
    pending_token: Option<(Token, Range<usize>)>,
    /// Tokens to consume before the live tokenizer. Used to replay a buffered
    /// `<table>` body when it turns out to be layout scaffolding.
    injected: VecDeque<(Token, Range<usize>)>,
    /// While `true`, [`Parser::pull_token`] stops at the end of `injected`
    /// instead of falling through to the live tokenizer, keeping a replay
    /// bounded to its buffered tokens.
    replaying: bool,
    source: &'a str,
    /// Where the last token is in the source.
    token_range: Range<usize>,
    /// Whether images are part of the document.
    reads_images: bool,
    /// Whether elements that are not editable are read as a whole.
    locks_blocks: bool,
    /// Where the elements start that are open, but have no meaning of their own.
    /// Only those since the last block, i.e. right in front of the next text.
    open_elements: Vec<usize>,
    /// The `<div>` elements that are open, along with the alert if it is one.
    open_divs: Vec<Option<ParagraphNode>>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            tokenizer: Tokenizer::new(input),
            document: Vec::new(),
            breadcrumbs: Vec::new(),
            list_item_level: 0,
            skip_stack: Vec::new(),
            pending_token: None,
            injected: VecDeque::new(),
            replaying: false,
            source: input,
            token_range: 0..0,
            reads_images: false,
            locks_blocks: false,
            open_elements: Vec::new(),
            open_divs: Vec::new(),
        }
    }

    /// Returns the next token from, in order: the single put-back slot, the
    /// replay buffer, and finally the live tokenizer. During a bounded replay
    /// (`replaying`) the live tokenizer is never touched.
    fn pull_token(&mut self) -> Result<Token, TokenizerError> {
        let next = if let Some(next) = self.pending_token.take() {
            Some(next)
        } else if let Some(next) = self.injected.pop_front() {
            Some(next)
        } else if self.replaying {
            None
        } else {
            let start = self.tokenizer.position();
            let token = self.tokenizer.next_token().map(normalize_void_element);
            token
                .ok()
                .map(|token| (token, start..self.tokenizer.position()))
        };
        match next {
            Some((token, range)) => {
                self.token_range = range;
                Ok(token)
            }
            None => {
                self.token_range.start = self.token_range.end;
                Err(TokenizerError::Eof)
            }
        }
    }

    /// Makes [`Parser::pull_token`] return the token once more.
    fn put_back(&mut self, token: Token) {
        self.pending_token = Some((token, self.token_range.clone()));
    }

    /// Returns the paragraphs, and which part of the source they came from.
    fn parse(mut self) -> Result<(Vec<Paragraph>, Vec<SourceBlock>), HtmlError> {
        while let Ok(token) = self.pull_token() {
            self.process_token(token)?;
        }

        let (paragraphs, blocks) =
            ParagraphBuilder::to_blocks(&self.document, |paragraph| !is_empty_list(paragraph));
        Ok((paragraphs, separate_blocks(blocks)))
    }

    fn process_token(&mut self, token: Token) -> Result<(), HtmlError> {
        if self.process_skipped_tags(&token) {
            return Ok(());
        }
        self.track_open_elements(&token);

        match token {
            Token::StartElement(start) => {
                let tag = lowercase_name(start.name());

                if self.locks_blocks && locked::is_locked(&start) && self.read_locked(&start)? {
                    return Ok(());
                }

                if tag == "table" {
                    return self.read_table(&start);
                }

                if tag == "hr" {
                    // `<hr>` is a void element; emit the rule and ignore any
                    // stray `</hr>` that follows.
                    self.down(ParagraphType::HorizontalRule)?;
                    return Ok(());
                }

                if tag == "dl" {
                    self.down(ParagraphType::DefinitionList)?;
                    return Ok(());
                }

                if tag == "dt" {
                    return self.read_definition_term();
                }

                // `<dd>` needs no handler of its own: its block content flows
                // into the current definition item via `down`, and consecutive
                // `<dd>`s simply append more paragraphs to the one definition.

                if tag == "li" {
                    let parent = self
                        .parent()
                        .filter(|parent| parent.borrow().paragraph_type != ParagraphType::Alert);
                    let parent = match parent {
                        Some(parent) => parent,
                        None => {
                            // There is no tag for the list.
                            let list = self.down(ParagraphType::UnorderedList)?;
                            let start = self.token_range.start;
                            list.borrow_mut().range = start..start;
                            list.borrow_mut().content_range = start..start;
                            list
                        }
                    };

                    let parent_type = {
                        let borrowed = parent.borrow();
                        borrowed.paragraph_type
                    };
                    if parent_type != ParagraphType::UnorderedList
                        && parent_type != ParagraphType::OrderedList
                        && parent_type != ParagraphType::Checklist
                    {
                        return Err(HtmlError::UnexpectedListItem);
                    }

                    let range = self.token_range.clone();
                    parent.borrow_mut().start_new_list_item(range);
                    self.list_item_level += 1;
                    return Ok(());
                }

                if tag == "div" {
                    let after = &self.source[self.token_range.end..];
                    let alert = match alerts::find(&start, after) {
                        Some(kind) => {
                            let alert = self.down(ParagraphType::Alert)?;
                            alert.borrow_mut().alert = Some(kind);
                            Some(alert)
                        }
                        None => None,
                    };
                    self.open_divs.push(alert);
                    return Ok(());
                }

                let is_hidden_kind = |parent: ParagraphNode| {
                    tag == "span" && alerts::is_hidden_kind(&start, &parent.borrow())
                };
                if self.parent().is_some_and(is_hidden_kind) {
                    self.open_elements.pop();
                    self.skip_stack.push(tag);
                    return Ok(());
                }

                if tag == "aside" {
                    if let Some(label) = read_footnote_label(&start) {
                        let footnote = self.down(ParagraphType::Footnote)?;
                        footnote.borrow_mut().footnote_label = label;
                        return Ok(());
                    }
                }

                if let Some(para_type) = paragraph_type_for(&tag) {
                    return self.read_paragraph(para_type, Some(tag), None);
                }

                if inline_style_for(&tag).is_some() {
                    self.put_back(Token::StartElement(start));
                    return self.read_paragraph(ParagraphType::Text, None, None);
                }
            }
            Token::EndElement(end) => {
                let tag = lowercase_name(end.name());

                if tag == "div" {
                    if let Some(Some(alert)) = self.open_divs.pop() {
                        self.close_alert(&alert, self.token_range.clone());
                    }
                    return Ok(());
                }

                if !self.close_open_alerts(&tag) {
                    return Ok(());
                }

                if tag == "li" {
                    if self.list_item_level > 0 {
                        self.list_item_level -= 1;
                    }
                    if let Some(list) = self.parent() {
                        let range = self.token_range.clone();
                        list.borrow_mut().end_list_item(range);
                    }
                    return Ok(());
                }

                if tag == "dl" {
                    return self.up(ParagraphType::DefinitionList);
                }

                if tag == "aside" {
                    // Most of them are something else.
                    let is_footnote = self.parent().is_some_and(|parent| {
                        parent.borrow().paragraph_type == ParagraphType::Footnote
                    });
                    if is_footnote {
                        return self.up(ParagraphType::Footnote);
                    }
                    return Ok(());
                }

                // `</dt>` and `</dd>` are consumed while their content is read;
                // any that reach here (e.g. after a nested block closed the
                // description) are structurally benign.
                if tag == "dt" || tag == "dd" {
                    return Ok(());
                }

                // Stray table-structure closing tags are benign once the
                // dedicated reader has consumed its `<table>`.
                if matches!(
                    tag.as_str(),
                    "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
                ) {
                    return Ok(());
                }

                if let Some(para_type) = paragraph_type_for(&tag) {
                    if para_type.is_leaf() {
                        return Ok(());
                    }
                    return self.up(para_type);
                }
            }
            Token::Text(raw) => {
                if raw.trim().is_empty() {
                    return Ok(());
                }

                return self.read_paragraph(ParagraphType::Text, None, Some(raw));
            }
            Token::EmptyElement(empty) if lowercase_name(empty.name()) == "hr" => {
                self.down(ParagraphType::HorizontalRule)?;
            }
            Token::EmptyElement(empty)
                if (self.reads_images && is_image(&empty))
                    || (is_checkbox(&empty) && self.is_in_list_item()) =>
            {
                self.put_back(Token::EmptyElement(empty));
                return self.read_paragraph(ParagraphType::Text, None, None);
            }
            _ => {}
        }

        Ok(())
    }

    fn track_open_elements(&mut self, token: &Token) {
        let Some(element) = token.as_element() else {
            return;
        };
        let name = lowercase_name(element.name());
        if is_block_level(&name) || paragraph_type_for(&name).is_some() {
            self.open_elements.clear();
        } else if inline_style_for(&name).is_none() {
            match token {
                Token::StartElement(_) => self.open_elements.push(self.token_range.start),
                Token::EndElement(_) => {
                    self.open_elements.pop();
                }
                _ => {}
            }
        }
    }

    /// The range of text that isn't in an element of its own. If an element around it
    /// ends in there, its start is included.
    fn bare_range(&mut self, range: Range<usize>) -> Range<usize> {
        let mut range = trim_range(self.source, range);
        let open_elements = std::mem::take(&mut self.open_elements);
        let missing = unbalanced_tags(&self.source[range.clone()]).1.len();
        if missing > 0 && missing <= open_elements.len() {
            range.start = open_elements[open_elements.len() - missing];
        }
        trim_unbalanced(self.source, range)
    }

    fn read_paragraph(
        &mut self,
        para_type: ParagraphType,
        end_tag: Option<String>,
        start_text: Option<String>,
    ) -> Result<(), HtmlError> {
        let node = self.down(para_type)?;
        let content_start = match end_tag {
            Some(_) => self.token_range.end,
            None => self.token_range.start,
        };

        // An empty code block is kept if there is at least a line break in it.
        let mut is_blank_code = false;
        let (mut content, extra_token, closed) = if para_type == ParagraphType::CodeBlock {
            let (mut text, token, closed) =
                self.read_preformatted_content(end_tag.as_deref(), start_text)?;
            let has_text = !text.is_empty();
            // The line breaks after `<pre>` and at the end are not shown. One that is
            // in another element, as in `<pre><code>`, is a part of the text, though.
            if self.source[content_start..].starts_with(['\n', '\r']) {
                strip_first_line_break(&mut text);
            }
            strip_last_line_break(&mut text);
            is_blank_code = has_text && text.is_empty();
            let spans = if text.is_empty() {
                Vec::new()
            } else {
                vec![Span::new_text(text)]
            };
            (spans, token, closed)
        } else {
            self.read_content(end_tag.as_deref(), start_text)?
        };

        if para_type.is_leaf() {
            let end = if closed {
                self.token_range.clone()
            } else {
                self.token_range.start..self.token_range.start
            };
            let content_range = match end_tag {
                Some(_) if closed => content_start..end.start,
                Some(_) => trim_range(self.source, content_start..end.start),
                None => self.bare_range(content_start..end.start),
            };
            let mut node = node.borrow_mut();
            node.content_range = content_range;
            node.range = match end_tag {
                Some(_) if closed => node.range.start..end.end,
                Some(_) => node.range.start..node.content_range.end,
                None => node.content_range.clone(),
            };
            if para_type == ParagraphType::CodeBlock {
                node.language = code_language(&self.source[node.range.clone()]);
            }
        }

        if para_type != ParagraphType::CodeBlock {
            trim_trailing_line_breaks(&mut content);
        }

        if para_type == ParagraphType::Quote && has_meaningful_content(&content) {
            let text_para = self.down(ParagraphType::Text)?;
            {
                let range = content_start..self.token_range.start;
                let range = trim_unbalanced(self.source, trim_range(self.source, range));
                let mut text_para = text_para.borrow_mut();
                text_para.content = content;
                text_para.content_range = range.clone();
                text_para.range = range;
            }
            let _ = self.up(ParagraphType::Text);
        } else if (para_type == ParagraphType::Text && !content.is_empty())
            || matches!(
                para_type,
                ParagraphType::Header1
                    | ParagraphType::Header2
                    | ParagraphType::Header3
                    | ParagraphType::Header4
                    | ParagraphType::Header5
                    | ParagraphType::Header6
                    | ParagraphType::CodeBlock
            )
        {
            node.borrow_mut().content = content;
        }

        let should_remove_empty = if para_type.is_leaf() {
            let borrowed = node.borrow();
            borrowed.content.is_empty()
                && borrowed.children.is_empty()
                && borrowed.entries.is_empty()
                && !is_blank_code
        } else {
            false
        };

        if let Some(token) = extra_token {
            if should_remove_empty {
                self.remove_leaf(&node);
            }
            self.process_token(token)?;
            return Ok(());
        }

        if closed && !para_type.is_leaf() {
            self.up(para_type)?;
        }

        if should_remove_empty {
            self.remove_leaf(&node);
        }

        Ok(())
    }

    fn read_preformatted_content(
        &mut self,
        end_tag: Option<&str>,
        start_text: Option<String>,
    ) -> Result<(String, Option<Token>, bool), HtmlError> {
        let mut buffer = String::new();
        if let Some(text) = start_text {
            if !text.is_empty() {
                buffer.push_str(&decode_html(text));
            }
        }

        loop {
            let (text, token) = self.read_text()?;

            if !text.is_empty() {
                buffer.push_str(&decode_html(text));
            }

            let Some(token) = token else {
                return Ok((buffer, None, false));
            };

            if is_line_break(&token) {
                buffer.push('\n');
                continue;
            }

            if let Some(end_tag) = end_tag {
                if let Token::EndElement(ref end) = token {
                    if lowercase_name(end.name()) == end_tag {
                        return Ok((buffer, None, true));
                    }
                }
            }

            match token {
                Token::StartElement(start) => {
                    let name = lowercase_name(start.name());
                    if should_skip_tag(&name) {
                        continue;
                    }

                    if is_block_level(&name) {
                        return Ok((buffer, Some(Token::StartElement(start)), false));
                    }

                    let (nested_text, extra_token, closed) =
                        self.read_preformatted_content(Some(&name), None)?;
                    buffer.push_str(&nested_text);
                    if let Some(extra) = extra_token {
                        return Ok((buffer, Some(extra), closed));
                    }
                    if !closed {
                        continue;
                    }
                }
                Token::EmptyElement(empty) => {
                    let name = lowercase_name(empty.name());
                    if should_skip_tag(&name) {
                        continue;
                    }
                    if is_line_break_element(&name) {
                        buffer.push('\n');
                    }
                }
                Token::EndElement(end) => {
                    let name = lowercase_name(end.name());
                    if Some(name.as_str()) == end_tag {
                        return Ok((buffer, None, true));
                    }
                    if is_block_level(&name) {
                        return Ok((buffer, Some(Token::EndElement(end)), false));
                    }
                    return Ok((buffer, Some(Token::EndElement(end)), false));
                }
                _ => {}
            }
        }
    }

    fn read_content(
        &mut self,
        end_tag: Option<&str>,
        start_text: Option<String>,
    ) -> Result<(Vec<Span>, Option<Token>, bool), HtmlError> {
        let mut spans = BufferedSpanList::new();
        if let Some(text) = start_text {
            if !text.is_empty() {
                spans.add_text(text);
            }
        }

        loop {
            let (text, token) = self.read_text()?;

            if !text.is_empty() {
                spans.add_text(text);
            }

            let Some(token) = token else {
                return Ok((spans.close(), None, false));
            };

            if let Some(end_tag) = end_tag {
                if let Token::EndElement(ref end) = token {
                    if lowercase_name(end.name()) == end_tag {
                        return Ok((spans.close(), None, true));
                    }
                }
            }

            if is_line_break(&token) {
                spans.add_line_break();
                continue;
            }

            if let Some(element) = token.as_element() {
                let name = lowercase_name(element.name());
                if is_block_level(&name) {
                    return Ok((spans.close(), Some(token), false));
                }
            }

            match token {
                Token::StartElement(start) => {
                    let name = lowercase_name(start.name());
                    if should_skip_tag(&name) {
                        continue;
                    }

                    let outcome = self.read_element(&start, &name)?;
                    if should_skip_link_span(&outcome.span, outcome.had_visible_text)
                        || should_skip_empty_styled_span(&outcome.span)
                    {
                        continue;
                    }
                    spans.add(outcome.span);
                }
                Token::EmptyElement(empty) => {
                    let name = lowercase_name(empty.name());
                    if should_skip_tag(&name) {
                        continue;
                    }

                    if self.reads_images && is_image(&empty) {
                        spans.add(image_span(&empty));
                        continue;
                    }

                    if name == "input" {
                        if is_checkbox(&empty) {
                            let checked = empty
                                .attributes()
                                .iter()
                                .any(|attribute| attribute.name.eq_ignore_ascii_case("checked"));
                            self.mark_current_list_item_checkbox(checked);
                        }
                        continue;
                    }

                    if is_line_break_element(&name) {
                        spans.add_line_break();
                    }
                }
                _ => {}
            }
        }
    }

    /// Reads the rest of an inline element.
    fn read_element(
        &mut self,
        start: &StartElementToken,
        name: &str,
    ) -> Result<SpanOutcome, HtmlError> {
        let style = inline_style_for(name).unwrap_or(InlineStyle::None);
        let link_target = if style == InlineStyle::Link {
            start.attribute("href")
        } else {
            None
        };
        let footnote = link_target
            .as_deref()
            .filter(|_| has_class(start, FOOTNOTE_REFERENCE_CLASS))
            .and_then(|target| target.strip_prefix('#')?.strip_prefix(FOOTNOTE_ID))
            .map(|id| footnote_label(&decode_html(id.to_string())));
        let mut outcome = self.read_span(style, name, link_target)?;
        if let Some(label) = footnote {
            outcome.span = Span::new_footnote(label);
        } else if name == "sup"
            && matches!(outcome.span.children.as_slice(), [span] if footnotes::is_reference(span))
        {
            outcome.span = outcome.span.children.remove(0);
        }
        Ok(outcome)
    }

    fn read_span(
        &mut self,
        style: InlineStyle,
        end_tag: &str,
        link_target: Option<String>,
    ) -> Result<SpanOutcome, HtmlError> {
        let mut children = Vec::new();
        let mut first = true;
        let link_target = link_target.map(decode_html);
        let mut had_visible_text = false;

        loop {
            let (text, token) = self.read_text()?;

            if !text.is_empty() {
                let collapsed = collapse_whitespace(&text, first, false);
                let decoded = decode_html(collapsed);
                if !decoded.is_empty() {
                    if !decoded.trim().is_empty() {
                        had_visible_text = true;
                    }
                    children.push(Span::new_text(decoded));
                    if let Some(last) = children.last() {
                        first = last.ends_with_line_break();
                    }
                }
            }

            let Some(token) = token else {
                let span = build_span(style, children, link_target.clone());
                return Ok(SpanOutcome {
                    span,
                    had_visible_text,
                });
            };

            if is_line_break(&token) {
                if let Some(last) = children.last_mut() {
                    if last.children.is_empty() {
                        last.text.push('\n');
                    } else {
                        children.push(Span::new_text("\n"));
                    }
                } else {
                    children.push(Span::new_text("\n"));
                }
                first = true;
                continue;
            }

            match token {
                Token::StartElement(start) => {
                    let name = lowercase_name(start.name());
                    if is_block_level(&name) {
                        // Whoever reads the paragraph has to know about it.
                        self.put_back(Token::StartElement(start));
                        let span = build_span(style, children, link_target.clone());
                        return Ok(SpanOutcome {
                            span,
                            had_visible_text,
                        });
                    }

                    let outcome = self.read_element(&start, &name)?;
                    if should_skip_link_span(&outcome.span, outcome.had_visible_text)
                        || should_skip_empty_styled_span(&outcome.span)
                    {
                        continue;
                    }
                    if outcome.had_visible_text {
                        had_visible_text = true;
                    }
                    children.push(outcome.span);
                    if let Some(last) = children.last() {
                        first = last.ends_with_line_break();
                    }
                }
                Token::EndElement(end) => {
                    let name = lowercase_name(end.name());
                    if name == end_tag || is_block_level(&name) {
                        if name != end_tag {
                            self.put_back(Token::EndElement(end));
                        }
                        let span = build_span(style, children, link_target.clone());
                        return Ok(SpanOutcome {
                            span,
                            had_visible_text,
                        });
                    }
                }
                Token::EmptyElement(empty) if self.reads_images && is_image(&empty) => {
                    children.push(image_span(&empty));
                    had_visible_text = true;
                    first = false;
                }
                _ => {}
            }
        }
    }

    fn read_table(&mut self, start: &StartElementToken) -> Result<(), HtmlError> {
        // Buffer the whole table once. We need the tokens twice: to build rows
        // for the keep-or-flatten decision, and — if the table is layout
        // scaffolding — to replay the cell contents as ordinary block flow.
        let table_start = self.token_range.clone();
        let body = self.collect_table_tokens()?;
        let table_end = self.token_range.clone();
        let rows = self.rows_from_tokens(body.clone())?;

        let is_layout = self.parent().is_some_and(|parent| {
            alerts::is_layout_table(self.source, &parent.borrow(), table_start.start)
        });
        // There are no blocks in the cells of a table.
        let has_locked_block = self.locks_blocks
            && body.iter().any(
                |(token, _)| matches!(token, Token::StartElement(start) if locked::is_locked(start)),
            );

        if !is_layout && !has_locked_block && is_genuine_table(start, &rows) {
            let node = self.down(ParagraphType::Table)?;
            node.borrow_mut().table_rows = rows;
            self.up(ParagraphType::Table)?;
            let mut node = node.borrow_mut();
            node.range = table_start.start..table_end.end;
            node.content_range = table_start.end..table_end.start;
        } else {
            // The `<table>` is layout scaffolding (presentational role, a single
            // row/column, or no real content) rather than tabular data. HTML
            // mail in particular nests dozens of such tables purely for spacing.
            // Drop the structure and re-parse the contents as normal block flow:
            // `<tr>`/`<td>`/`<th>` carry no semantics of their own and are
            // ignored, so lists, headings, and paragraphs survive intact —
            // exactly how documents read before table support existed.
            self.replay_tokens(body)?;
            self.token_range = table_end;
        }

        Ok(())
    }

    /// Consumes the current `<table>` (its opening tag already read) and returns
    /// every token up to, but excluding, the matching `</table>`. Nested tables
    /// are retained so they can be re-evaluated on their own merits on replay.
    fn collect_table_tokens(&mut self) -> Result<Vec<(Token, Range<usize>)>, HtmlError> {
        let mut buffer = Vec::new();
        let mut depth = 1usize;

        while let Ok(token) = self.pull_token() {
            match &token {
                Token::EndElement(end) if lowercase_name(end.name()) == "table" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Token::StartElement(start) if lowercase_name(start.name()) == "table" => {
                    depth += 1;
                }
                _ => {}
            }

            buffer.push((token, self.token_range.clone()));
        }

        Ok(buffer)
    }

    /// Builds the table rows from a buffered body without disturbing the live
    /// token stream. Used only to decide whether the table is genuine.
    fn rows_from_tokens(
        &mut self,
        tokens: Vec<(Token, Range<usize>)>,
    ) -> Result<Vec<TableRow>, HtmlError> {
        self.run_over_tokens(tokens, |parser| parser.read_table_body())
    }

    /// Re-runs buffered tokens through the normal block-flow parser, so a layout
    /// table's contents become regular paragraphs, lists, and headings.
    fn replay_tokens(&mut self, tokens: Vec<(Token, Range<usize>)>) -> Result<(), HtmlError> {
        self.run_over_tokens(tokens, |parser| {
            while let Ok(token) = parser.pull_token() {
                parser.process_token(token)?;
            }
            Ok(())
        })
    }

    /// Runs `f` with `tokens` queued as the sole token source (the live
    /// tokenizer is fenced off via `replaying`), restoring the previous token
    /// state afterwards. This makes the helper reentrant for nested tables.
    fn run_over_tokens<T>(
        &mut self,
        tokens: Vec<(Token, Range<usize>)>,
        f: impl FnOnce(&mut Self) -> Result<T, HtmlError>,
    ) -> Result<T, HtmlError> {
        let saved_injected = std::mem::replace(&mut self.injected, VecDeque::from(tokens));
        let saved_pending = self.pending_token.take();
        let saved_replaying = self.replaying;
        self.replaying = true;

        let result = f(self);

        self.injected = saved_injected;
        self.pending_token = saved_pending;
        self.replaying = saved_replaying;

        result
    }

    fn read_table_body(&mut self) -> Result<Vec<TableRow>, HtmlError> {
        let mut rows = Vec::new();

        loop {
            let Some(token) = self.next_table_token()? else {
                return Ok(rows);
            };

            match token {
                Token::StartElement(start) => {
                    let name = lowercase_name(start.name());
                    match name.as_str() {
                        "thead" | "tbody" | "tfoot" | "colgroup" | "caption" | "col" => {}
                        "tr" => {
                            let row = self.read_table_row()?;
                            if !row.cells.is_empty() {
                                rows.push(row);
                            }
                        }
                        "th" | "td" => {
                            // Implicit row for orphan cells.
                            let mut row = TableRow::new();
                            let is_header = name == "th";
                            let cell = self.read_table_cell(is_header, &name)?;
                            row.cells.push(cell);
                            let mut trailing = self.read_table_row()?;
                            row.cells.append(&mut trailing.cells);
                            if !row.cells.is_empty() {
                                rows.push(row);
                            }
                        }
                        _ => {}
                    }
                }
                Token::EndElement(end) => {
                    let name = lowercase_name(end.name());
                    if name == "table" {
                        return Ok(rows);
                    }
                }
                _ => {}
            }
        }
    }

    fn read_table_row(&mut self) -> Result<TableRow, HtmlError> {
        let mut row = TableRow::new();

        loop {
            let Some(token) = self.next_table_token()? else {
                return Ok(row);
            };

            match token {
                Token::StartElement(start) => {
                    let name = lowercase_name(start.name());
                    match name.as_str() {
                        "th" => {
                            let cell = self.read_table_cell(true, &name)?;
                            row.cells.push(cell);
                        }
                        "td" => {
                            let cell = self.read_table_cell(false, &name)?;
                            row.cells.push(cell);
                        }
                        "tr" => {
                            // Missing `</tr>`; yield control to the table reader.
                            self.put_back(Token::StartElement(start));
                            return Ok(row);
                        }
                        _ => {}
                    }
                }
                Token::EndElement(end) => {
                    let name = lowercase_name(end.name());
                    if name == "tr" {
                        return Ok(row);
                    }
                    if matches!(name.as_str(), "table" | "thead" | "tbody" | "tfoot") {
                        self.put_back(Token::EndElement(end));
                        return Ok(row);
                    }
                }
                _ => {}
            }
        }
    }

    fn read_table_cell(&mut self, is_header: bool, end_tag: &str) -> Result<TableCell, HtmlError> {
        // Real-world HTML frequently wraps cell content in `<div>`, `<p>`, and
        // similar block-level containers. Flatten those wrappers so the cell
        // ends up with the combined inline content rather than an empty shell.
        let mut content: Vec<Span> = Vec::new();

        loop {
            let (mut spans, extra, closed) = self.read_content(Some(end_tag), None)?;

            if !spans.is_empty() {
                if !content.is_empty() {
                    content.push(Span::new_text("\n"));
                }
                content.append(&mut spans);
            }

            if closed {
                break;
            }

            let Some(token) = extra else {
                break;
            };

            let name = match &token {
                Token::StartElement(e) => lowercase_name(e.name()),
                Token::EndElement(e) => lowercase_name(e.name()),
                _ => {
                    self.put_back(token);
                    break;
                }
            };

            if matches!(
                name.as_str(),
                "td" | "th" | "tr" | "table" | "thead" | "tbody" | "tfoot"
            ) {
                self.put_back(token);
                break;
            }

            // Other block-level wrappers (div, p, li, h1..h3, blockquote, ul,
            // ol, hr) are dropped; their inline text keeps flowing into the
            // current cell.
        }

        trim_trailing_line_breaks(&mut content);
        trim_trailing_inline_whitespace(&mut content);

        Ok(TableCell::new(is_header).with_content(content))
    }

    fn next_table_token(&mut self) -> Result<Option<Token>, HtmlError> {
        loop {
            let token = match self.pull_token() {
                Ok(token) => token,
                Err(TokenizerError::Eof) => return Ok(None),
            };

            if self.process_skipped_tags(&token) {
                continue;
            }

            if let Token::Text(ref raw) = token {
                if raw.trim().is_empty() {
                    continue;
                }
            }

            return Ok(Some(token));
        }
    }

    fn read_text(&mut self) -> Result<(String, Option<Token>), HtmlError> {
        let mut buffer = String::new();

        loop {
            let token = match self.pull_token() {
                Ok(token) => token,
                Err(TokenizerError::Eof) => return Ok((buffer, None)),
            };

            if self.process_skipped_tags(&token) {
                continue;
            }

            if let Token::Text(raw) = &token {
                buffer.push_str(raw);
                continue;
            }

            return Ok((buffer, Some(token)));
        }
    }

    fn down(&mut self, para_type: ParagraphType) -> Result<ParagraphNode, HtmlError> {
        let mut builder = ParagraphBuilder::new(para_type);
        builder.range = self.token_range.clone();
        builder.content_range = self.token_range.end..self.token_range.end;
        let node = Rc::new(RefCell::new(builder));

        if let Some(parent) = self.parent() {
            let parent_type = {
                let borrowed = parent.borrow();
                if borrowed.paragraph_type.is_leaf() {
                    return Err(HtmlError::InvalidParagraphNesting {
                        parent: borrowed.paragraph_type,
                        child: para_type,
                    });
                }
                borrowed.paragraph_type
            };

            match parent_type {
                ParagraphType::OrderedList
                | ParagraphType::UnorderedList
                | ParagraphType::Checklist => {
                    let mut parent_mut = parent.borrow_mut();
                    parent_mut.ensure_current_list_item();
                    parent_mut
                        .entries
                        .last_mut()
                        .expect("list entry present")
                        .push(Rc::clone(&node));
                }
                ParagraphType::DefinitionList => {
                    // Block content inside a `<dd>` attaches to the current
                    // description slot of the current definition item.
                    parent
                        .borrow_mut()
                        .push_to_current_definition(Rc::clone(&node));
                }
                _ => parent.borrow_mut().children.push(Rc::clone(&node)),
            }
        } else {
            self.document.push(Rc::clone(&node));
        }

        if !para_type.is_leaf() {
            self.breadcrumbs.push(Rc::clone(&node));
        }

        Ok(node)
    }

    fn up(&mut self, expected: ParagraphType) -> Result<(), HtmlError> {
        let Some(current) = self.breadcrumbs.last() else {
            return Ok(());
        };

        let current_type = current.borrow().paragraph_type;
        if !current_type.matches_closing_tag(expected) {
            return Err(HtmlError::ParagraphCloseMismatch {
                expected,
                found: current_type,
            });
        }

        {
            let mut current = current.borrow_mut();
            current.content_range.end = self.token_range.start;
            current.range.end = self.token_range.end;
            if current_type == ParagraphType::Quote {
                alerts::read_quote(self.source, &mut current);
            } else if current_type == ParagraphType::Footnote {
                remove_label(self.source, &mut current, FOOTNOTE_LABEL_CLASS);
            }
        }
        self.breadcrumbs.pop();
        Ok(())
    }

    /// Closes an alert with the tag at `end`, and everything in it that is still open.
    fn close_alert(&mut self, alert: &ParagraphNode, end: Range<usize>) {
        let position = self
            .breadcrumbs
            .iter()
            .rposition(|node| Rc::ptr_eq(node, alert));
        // It may have been closed by the end of something around it.
        let Some(position) = position else {
            return;
        };
        self.breadcrumbs.truncate(position);
        let mut alert = alert.borrow_mut();
        alert.content_range.end = end.start;
        alert.range.end = end.end;
        alerts::remove_title(self.source, &mut alert);
    }

    /// Closes alerts that lack their end tag, if the one with the given name belongs to
    /// something around them. Returns `false` if there is nothing that it could close.
    fn close_open_alerts(&mut self, tag: &str) -> bool {
        let is_closed_by_tag = |node: &ParagraphNode| {
            let paragraph_type = node.borrow().paragraph_type;
            match tag {
                "li" => matches!(
                    paragraph_type,
                    ParagraphType::UnorderedList
                        | ParagraphType::OrderedList
                        | ParagraphType::Checklist
                ),
                "dl" => paragraph_type == ParagraphType::DefinitionList,
                "aside" => paragraph_type == ParagraphType::Footnote,
                _ => paragraph_type_for(tag)
                    .is_some_and(|closing| paragraph_type.matches_closing_tag(closing)),
            }
        };
        let is_alert = |node: &ParagraphNode| node.borrow().paragraph_type == ParagraphType::Alert;
        if !self.parent().is_some_and(|parent| is_alert(&parent)) {
            return true;
        }
        if !self.breadcrumbs.iter().any(is_closed_by_tag) {
            return false;
        }
        while let Some(alert) = self.parent().filter(is_alert) {
            let end = self.token_range.start;
            self.close_alert(&alert, end..end);
        }
        true
    }

    fn is_in_list_item(&self) -> bool {
        self.parent().is_some_and(|parent| {
            let parent = parent.borrow();
            !parent.entries.is_empty()
        })
    }

    fn parent(&self) -> Option<ParagraphNode> {
        self.breadcrumbs.last().cloned()
    }

    fn remove_leaf(&mut self, node: &ParagraphNode) {
        if let Some(parent) = self.parent() {
            let parent_type = parent.borrow().paragraph_type;

            match parent_type {
                ParagraphType::OrderedList
                | ParagraphType::UnorderedList
                | ParagraphType::Checklist => {
                    let mut parent_mut = parent.borrow_mut();
                    if let Some(entry) = parent_mut.entries.last_mut() {
                        if let Some(last) = entry.last() {
                            if Rc::ptr_eq(last, node) {
                                entry.pop();
                            }
                        }
                    }
                }
                ParagraphType::DefinitionList => {
                    let mut parent_mut = parent.borrow_mut();
                    if let Some(item) = parent_mut.definition_items.last_mut() {
                        if let Some(last) = item.definition.last() {
                            if Rc::ptr_eq(last, node) {
                                item.definition.pop();
                            }
                        }
                    }
                }
                _ => {
                    let mut parent_mut = parent.borrow_mut();
                    if let Some(last) = parent_mut.children.last() {
                        if Rc::ptr_eq(last, node) {
                            parent_mut.children.pop();
                        }
                    }
                }
            }
        } else if let Some(last) = self.document.last() {
            if Rc::ptr_eq(last, node) {
                self.document.pop();
            }
        }
    }

    fn mark_current_list_item_checkbox(&mut self, checked: bool) {
        if let Some(list_node) = self
            .breadcrumbs
            .iter()
            .rev()
            .find(|node| {
                matches!(
                    node.borrow().paragraph_type,
                    ParagraphType::UnorderedList
                        | ParagraphType::OrderedList
                        | ParagraphType::Checklist
                )
            })
            .cloned()
        {
            let range = self.token_range.clone();
            let mut list_node = list_node.borrow_mut();
            list_node.mark_current_list_item_checkbox(checked);
            if let Some(item) = list_node.item_ranges.last_mut() {
                item.checkbox = Some(range);
            }
        }
    }

    /// Reads a `<dt>` term and records it on the nearest open definition list. A
    /// term that arrives after a description starts a new definition group.
    ///
    /// A term holds inline content, but HTML5 permits flow content inside
    /// `<dt>`, so block wrappers such as `<dt><p>Apple</p></dt>` do occur. There
    /// is no structure a term can keep them in, so they are flattened: the
    /// wrapper is dropped and its text joins the term, with a line break between
    /// what were separate blocks. Only a tag that begins the next part of the
    /// list — or ends it — closes the term.
    fn read_definition_term(&mut self) -> Result<(), HtmlError> {
        let mut chunks: Vec<Vec<Span>> = Vec::new();
        let mut pending = None;

        loop {
            let (chunk, extra_token, _closed) = self.read_content(Some("dt"), None)?;
            chunks.push(chunk);

            // No token means `</dt>` was consumed or the input ran out.
            let Some(token) = extra_token else { break };

            if closes_definition_term(&token) {
                pending = Some(token);
                break;
            }
            // Otherwise the tag is a wrapper to see through; keep reading.
        }

        let mut content: Vec<Span> = Vec::new();
        for mut chunk in chunks {
            trim_trailing_line_breaks(&mut chunk);
            trim_trailing_inline_whitespace(&mut chunk);
            if chunk.iter().all(|span| span.is_content_empty()) {
                continue;
            }
            if !content.is_empty() {
                content.push(Span::new_text("\n"));
            }
            content.append(&mut chunk);
        }

        if let Some(dl) = self.nearest_definition_list() {
            dl.borrow_mut().add_definition_term(content);
        }

        if let Some(token) = pending {
            self.process_token(token)?;
        }

        Ok(())
    }

    /// Finds the innermost open `<dl>` on the breadcrumb stack.
    fn nearest_definition_list(&self) -> Option<ParagraphNode> {
        self.breadcrumbs
            .iter()
            .rev()
            .find(|node| node.borrow().paragraph_type == ParagraphType::DefinitionList)
            .cloned()
    }

    fn process_skipped_tags(&mut self, token: &Token) -> bool {
        if !self.skip_stack.is_empty() {
            match token {
                Token::StartElement(start) => {
                    self.skip_stack.push(lowercase_name(start.name()));
                }
                Token::EndElement(end) => {
                    let name = lowercase_name(end.name());
                    if let Some(pos) = self.skip_stack.iter().rposition(|item| item == &name) {
                        self.skip_stack.truncate(pos);
                    }
                }
                _ => {}
            }

            return true;
        }

        match token {
            Token::StartElement(start) => {
                let name = lowercase_name(start.name());
                if should_skip_tag(&name) {
                    self.skip_stack.push(name);
                    return true;
                }
            }
            Token::EmptyElement(empty) => {
                let name = lowercase_name(empty.name());
                if should_skip_tag(&name) {
                    return true;
                }
            }
            _ => {}
        }

        false
    }
}

#[derive(Debug, Error)]
enum HtmlError {
    #[error(
        "paragraphs not allowed inside leaf paragraph nodes when trying to add {child:?} below {parent:?}"
    )]
    InvalidParagraphNesting {
        parent: ParagraphType,
        child: ParagraphType,
    },
    #[error("unexpected list item outside list context")]
    UnexpectedListItem,
    #[error("cannot close {found:?} with {expected:?}")]
    ParagraphCloseMismatch {
        expected: ParagraphType,
        found: ParagraphType,
    },
}

/// A partially built definition-list item, mirroring [`DefinitionItem`] but
/// holding still-mutable [`ParagraphNode`]s for its definition.
#[derive(Debug, Default)]
struct DefinitionItemBuilder {
    terms: Vec<Vec<Span>>,
    definition: Vec<ParagraphNode>,
}

/// Where a list item is in the source.
#[derive(Debug, Default)]
struct ItemRange {
    range: Range<usize>,
    /// Without the tags.
    content: Range<usize>,
    checkbox: Option<Range<usize>>,
}

#[derive(Debug)]
struct ParagraphBuilder {
    paragraph_type: ParagraphType,
    /// The language of a code block.
    language: Option<String>,
    /// The kind and format of the alert, if it is one. Its type is that of a quote if it is a
    /// `<blockquote>`.
    alert: Option<(AlertKind, &'static alerts::Format)>,
    /// The label of a footnote.
    footnote_label: String,
    children: Vec<ParagraphNode>,
    content: Vec<Span>,
    entries: Vec<Vec<ParagraphNode>>,
    checklist_states: Vec<Option<bool>>,
    table_rows: Vec<TableRow>,
    definition_items: Vec<DefinitionItemBuilder>,
    /// Where the paragraph is in the source.
    range: Range<usize>,
    /// The same without the tags.
    content_range: Range<usize>,
    /// One for each of the `entries`.
    item_ranges: Vec<ItemRange>,
}

impl ParagraphBuilder {
    fn new(paragraph_type: ParagraphType) -> Self {
        Self {
            paragraph_type,
            language: None,
            alert: None,
            footnote_label: String::new(),
            children: Vec::new(),
            content: Vec::new(),
            entries: Vec::new(),
            checklist_states: Vec::new(),
            table_rows: Vec::new(),
            definition_items: Vec::new(),
            range: 0..0,
            content_range: 0..0,
            item_ranges: Vec::new(),
        }
    }

    /// Records a `<dt>` term. Because consecutive terms share the definition
    /// that follows them, a term appends to the current item unless that item
    /// already has definition content, in which case it starts a new one.
    fn add_definition_term(&mut self, term: Vec<Span>) {
        let start_new = self
            .definition_items
            .last()
            .map(|item| !item.definition.is_empty())
            .unwrap_or(true);
        if start_new {
            self.definition_items.push(DefinitionItemBuilder::default());
        }
        self.definition_items
            .last_mut()
            .expect("definition item present")
            .terms
            .push(term);
    }

    /// Attaches a block node to the current definition, materializing an item
    /// if a `<dd>` appears before any `<dt>`. Each `<dd>` contributes its block
    /// content as consecutive paragraphs of the single definition.
    fn push_to_current_definition(&mut self, node: ParagraphNode) {
        if self.definition_items.is_empty() {
            self.definition_items.push(DefinitionItemBuilder::default());
        }
        self.definition_items
            .last_mut()
            .expect("definition item present")
            .definition
            .push(node);
    }

    /// Starts an item with the tag at `range`.
    fn start_new_list_item(&mut self, range: Range<usize>) {
        self.entries.push(Vec::new());
        self.checklist_states.push(None);
        self.item_ranges.push(ItemRange {
            content: range.end..range.end,
            range,
            checkbox: None,
        });
    }

    /// Ends the current item with the tag at `range`.
    fn end_list_item(&mut self, range: Range<usize>) {
        if let Some(item) = self.item_ranges.last_mut() {
            item.content.end = range.start;
            item.range.end = range.end;
        }
    }

    fn ensure_current_list_item(&mut self) {
        if self.entries.is_empty() {
            self.entries.push(Vec::new());
            self.checklist_states.push(None);
            self.item_ranges.push(ItemRange::default());
        }
    }

    fn mark_current_list_item_checkbox(&mut self, checked: bool) {
        self.paragraph_type = ParagraphType::Checklist;
        self.ensure_current_list_item();
        if let Some(state) = self.checklist_states.last_mut() {
            *state = Some(checked);
        }
    }

    /// Converts nodes to paragraphs, and leaves out those that `keep` returns
    /// `false` for.
    fn to_blocks(
        nodes: &[ParagraphNode],
        keep: impl Fn(&Paragraph) -> bool,
    ) -> (Vec<Paragraph>, Vec<SourceBlock>) {
        let mut paragraphs = Vec::new();
        let mut blocks = Vec::new();
        for node in nodes {
            let (paragraph, mut block) = ParagraphBuilder::to_paragraph(node);
            if keep(&paragraph) {
                block.paragraphs = paragraphs.len()..paragraphs.len() + 1;
                paragraphs.push(paragraph);
                blocks.push(block);
            }
        }
        (paragraphs, blocks)
    }

    fn to_paragraph(node: &ParagraphNode) -> (Paragraph, SourceBlock) {
        let borrowed = node.borrow();
        let (children, child_blocks) =
            ParagraphBuilder::to_blocks(&borrowed.children, |child| !is_empty_list(child));

        let mut entries = Vec::new();
        let mut checklist_states = Vec::new();
        let mut items = Vec::new();

        for (idx, entry_nodes) in borrowed.entries.iter().enumerate() {
            let (entry, blocks) =
                ParagraphBuilder::to_blocks(entry_nodes, |child| !is_empty_list(child));

            if !list_entry_has_meaningful_content(&entry) {
                continue;
            }

            items.push(source_item(&borrowed.item_ranges[idx], blocks));
            entries.push(entry);
            let state = borrowed.checklist_states.get(idx).copied().unwrap_or(None);
            checklist_states.push(state);
        }

        let is_checklist = borrowed.paragraph_type == ParagraphType::Checklist
            || (!checklist_states.is_empty()
                && checklist_states.iter().all(|state| state.is_some()));

        let mut block = SourceBlock {
            range: borrowed.range.clone(),
            content: borrowed.content_range.clone(),
            paragraphs: 0..1,
            inner: Inner::Opaque,
        };
        let paragraph = if is_checklist {
            let mut checklist_items = Vec::new();
            let mut checklist_sources = Vec::new();
            for ((entry, state), mut source) in entries.into_iter().zip(checklist_states).zip(items)
            {
                let checked = state.unwrap_or(false);
                // Everything else is merged into the text or gets lost.
                let is_simple = matches!(
                    entry.as_slice(),
                    [Paragraph::Text { .. }]
                        | [Paragraph::Text { .. }, Paragraph::Checklist { .. }]
                );
                if !is_simple {
                    source.blocks.clear();
                }
                if let Some(item) = ParagraphBuilder::entry_to_checklist_item(entry, checked) {
                    checklist_items.push(item);
                    checklist_sources.push(source);
                }
            }
            block.inner = Inner::Items(checklist_sources);
            Paragraph::new_checklist().with_checklist_items(checklist_items)
        } else {
            match borrowed.paragraph_type {
                ParagraphType::Quote | ParagraphType::Alert | ParagraphType::Footnote => {
                    block.inner = Inner::Blocks(child_blocks)
                }
                ParagraphType::OrderedList | ParagraphType::UnorderedList => {
                    block.inner = Inner::Items(items);
                }
                _ => {}
            }
            match borrowed.paragraph_type {
                ParagraphType::Text => Paragraph::new_text().with_content(borrowed.content.clone()),
                ParagraphType::Header1 => {
                    Paragraph::new_header1().with_content(borrowed.content.clone())
                }
                ParagraphType::Header2 => {
                    Paragraph::new_header2().with_content(borrowed.content.clone())
                }
                ParagraphType::Header3 => {
                    Paragraph::new_header3().with_content(borrowed.content.clone())
                }
                ParagraphType::Header4 => {
                    Paragraph::new_header4().with_content(borrowed.content.clone())
                }
                ParagraphType::Header5 => {
                    Paragraph::new_header5().with_content(borrowed.content.clone())
                }
                ParagraphType::Header6 => {
                    Paragraph::new_header6().with_content(borrowed.content.clone())
                }
                ParagraphType::CodeBlock => Paragraph::new_code_block()
                    .with_language(borrowed.language.as_deref())
                    .with_content(borrowed.content.clone()),
                ParagraphType::Quote | ParagraphType::Alert => {
                    let kind = borrowed.alert.as_ref().map(|(kind, _)| kind.clone());
                    Paragraph::quote_or_alert(kind, children)
                }
                ParagraphType::Footnote => {
                    Paragraph::new_footnote(borrowed.footnote_label.clone()).with_children(children)
                }
                ParagraphType::OrderedList => Paragraph::new_ordered_list().with_entries(entries),
                ParagraphType::UnorderedList => {
                    Paragraph::new_unordered_list().with_entries(entries)
                }
                ParagraphType::Checklist => {
                    Paragraph::new_checklist().with_checklist_items(Vec::new())
                }
                ParagraphType::Table => {
                    Paragraph::new_table().with_rows(borrowed.table_rows.clone())
                }
                ParagraphType::HorizontalRule => Paragraph::new_horizontal_rule(),
                ParagraphType::DefinitionList => {
                    let items = borrowed
                        .definition_items
                        .iter()
                        .filter_map(ParagraphBuilder::to_definition_item)
                        .collect::<Vec<_>>();
                    Paragraph::new_definition_list().with_definition_items(items)
                }
            }
        };
        close_open_container(&mut block);
        (paragraph, block)
    }

    /// Converts a [`DefinitionItemBuilder`] into a finished [`DefinitionItem`],
    /// dropping empty terms and definition paragraphs. Returns `None` when
    /// nothing meaningful remains.
    fn to_definition_item(builder: &DefinitionItemBuilder) -> Option<DefinitionItem> {
        let terms = builder
            .terms
            .iter()
            .filter(|term| term.iter().any(|span| !span.is_content_empty()))
            .cloned()
            .collect::<Vec<_>>();

        let definition = builder
            .definition
            .iter()
            .map(|node| ParagraphBuilder::to_paragraph(node).0)
            .filter(|child| !is_empty_list(child) && paragraph_has_meaningful_content(child))
            .collect::<Vec<Paragraph>>();

        if terms.is_empty() && definition.is_empty() {
            return None;
        }

        Some(DefinitionItem { terms, definition })
    }

    fn entry_to_checklist_item(entry: Vec<Paragraph>, checked: bool) -> Option<ChecklistItem> {
        let mut item = ChecklistItem::new(checked);
        let mut content = Vec::new();

        for paragraph in entry {
            match paragraph {
                Paragraph::Checklist { mut items } => {
                    item.children.append(&mut items);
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
                _ => {}
            }
        }

        trim_trailing_line_breaks(&mut content);
        trim_trailing_inline_whitespace(&mut content);

        if content.is_empty() && item.children.is_empty() {
            return None;
        }

        item.content = content;
        Some(item)
    }
}

/// The source of a list item with the given content.
fn source_item(item: &ItemRange, blocks: Vec<SourceBlock>) -> SourceItem {
    let mut source = SourceItem {
        range: item.range.clone(),
        content: item.content.clone(),
        checkbox: item.checkbox.clone(),
        blocks,
    };
    let first = source.blocks.first().map_or(0, |block| block.range.start);
    let last = source.blocks.last().map_or(0, |block| block.range.end);
    if source.range.is_empty() {
        // There is no tag, the content is directly in the list.
        source.range = first..last;
        source.content = first..last;
    } else if last > source.content.end {
        // Either there is no closing tag, or something follows it that has to be in
        // an item, but isn't.
        source.range.end = last;
        source.content.end = last;
    }
    if !are_separate(&source.blocks, &source.content) {
        source.blocks.clear();
    }
    source
}

/// Fixes the end of a container without a closing tag, and makes sure that all of its
/// parts are where they should be. Otherwise, it can only be replaced as a whole.
fn close_open_container(block: &mut SourceBlock) {
    let end = match &block.inner {
        Inner::Blocks(blocks) => blocks.last().map(|block| block.range.end),
        Inner::Items(items) => items.last().map(|item| item.range.end),
        _ => return,
    };
    if let Some(end) = end.filter(|end| *end > block.content.end) {
        block.content.end = end;
        block.range.end = block.range.end.max(end);
    }
    let is_valid = match &block.inner {
        Inner::Blocks(blocks) => are_separate(blocks, &block.content),
        Inner::Items(items) => {
            let mut position = block.content.start;
            items.iter().all(|item| {
                let is_valid = position <= item.range.start && item.range.end <= block.content.end;
                position = item.range.end;
                is_valid
            })
        }
        _ => true,
    };
    if !is_valid {
        block.inner = Inner::Opaque;
    }
}

/// Whether the blocks are in order and inside of `range`.
fn are_separate(blocks: &[SourceBlock], range: &Range<usize>) -> bool {
    let mut position = range.start;
    blocks.iter().all(|block| {
        let is_valid = position <= block.range.start && block.range.end <= range.end;
        position = block.range.end;
        is_valid
    })
}

/// Merges blocks that overlap. This only happens if the HTML isn't valid.
fn separate_blocks(blocks: Vec<SourceBlock>) -> Vec<SourceBlock> {
    let mut separate: Vec<SourceBlock> = Vec::with_capacity(blocks.len());
    for block in blocks {
        match separate.last_mut() {
            Some(last) if last.range.end > block.range.start => {
                last.range.start = last.range.start.min(block.range.start);
                last.range.end = last.range.end.max(block.range.end);
                last.content = last.range.clone();
                last.paragraphs.end = block.paragraphs.end;
                last.inner = Inner::Opaque;
            }
            _ => separate.push(block),
        }
    }
    separate
}

/// The range without any whitespace at its ends.
fn trim_range(source: &str, range: Range<usize>) -> Range<usize> {
    if range.start >= range.end {
        return range.start..range.start;
    }
    let text = &source[range.clone()];
    let start = range.start + (text.len() - text.trim_start().len());
    start..(start + text.trim().len())
}

/// The start and end tags in `source` that have no counterpart.
fn unbalanced_tags(source: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut starts: Vec<(String, Range<usize>)> = Vec::new();
    let mut ends = Vec::new();
    let mut tokenizer = Tokenizer::new(source);
    loop {
        let start = tokenizer.position();
        let Ok(token) = tokenizer.next_token().map(normalize_void_element) else {
            break;
        };
        let range = start..tokenizer.position();
        match token {
            Token::StartElement(element) => {
                let name = lowercase_name(element.name());
                if !is_line_break_element(&name) {
                    starts.push((name, range));
                }
            }
            Token::EndElement(element) => {
                let name = lowercase_name(element.name());
                match starts.iter().rposition(|(start, _)| *start == name) {
                    Some(idx) => {
                        starts.remove(idx);
                    }
                    None => ends.push(range),
                }
            }
            _ => {}
        }
    }
    let starts = starts.into_iter().map(|(_, range)| range).collect();
    (starts, ends)
}

/// Leaves out tags at the start and the end of the range that belong to an element
/// which isn't completely in there.
fn trim_unbalanced(source: &str, range: Range<usize>) -> Range<usize> {
    let mut range = trim_range(source, range);
    let offset = range.start;
    let (starts, ends) = unbalanced_tags(&source[range.clone()]);
    for tag in starts {
        if offset + tag.start == range.start {
            range = trim_range(source, offset + tag.end..range.end);
        }
    }
    for tag in ends.into_iter().rev() {
        if offset + tag.end == range.end && offset + tag.start >= range.start {
            range = trim_range(source, range.start..offset + tag.start);
        }
    }
    range
}

/// The part of the range that is left without any elements around all of it that
/// are not part of the document, such as `<span class="a">`.
fn inside_unknown_elements(source: &str, range: Range<usize>) -> Range<usize> {
    let mut range = trim_range(source, range);
    loop {
        let text = &source[range.clone()];
        let mut tokenizer = Tokenizer::new(text);
        let Ok(Token::StartElement(start)) = tokenizer.next_token().map(normalize_void_element)
        else {
            return range;
        };
        let name = lowercase_name(start.name());
        if inline_style_for(&name).is_some() || is_line_break_element(&name) {
            return range;
        }
        let Some(end) = text.rfind("</").filter(|_| text.ends_with('>')) else {
            return range;
        };
        let inside = tokenizer.position()..end;
        let is_pair = lowercase_name(text[end + 2..text.len() - 1].trim()) == name;
        if !is_pair || inside.start > inside.end {
            return range;
        }
        let (starts, ends) = unbalanced_tags(&text[inside.clone()]);
        if !starts.is_empty() || !ends.is_empty() {
            // The two tags don't belong together.
            return range;
        }
        range = trim_range(source, range.start + inside.start..range.start + inside.end);
    }
}

/// Elements that never have any content usually lack the slash at their end.
fn normalize_void_element(token: Token) -> Token {
    match token {
        Token::StartElement(start)
            if matches!(
                lowercase_name(start.name()).as_str(),
                "area" | "col" | "embed" | "img" | "input" | "link" | "meta" | "source" | "wbr"
            ) =>
        {
            let raw = start.raw();
            let raw = raw.strip_suffix('>').unwrap_or(raw);
            Token::EmptyElement(EmptyElementToken::new(format!("{raw}/>")))
        }
        token => token,
    }
}

fn is_checkbox(element: &EmptyElementToken) -> bool {
    lowercase_name(element.name()) == "input"
        && element
            .attribute("type")
            .is_some_and(|value| value.eq_ignore_ascii_case("checkbox"))
}

fn is_image(element: &EmptyElementToken) -> bool {
    lowercase_name(element.name()) == "img"
}

/// The document model has no images, so this looks like a link to it.
fn image_span(element: &EmptyElementToken) -> Span {
    let attribute = |name| element.attribute(name).map(decode_html);
    let target = attribute("src").unwrap_or_default();
    let text = attribute("alt")
        .map(|text| collapse_whitespace(&text, true, true))
        .into_iter()
        .chain([target.clone(), element.raw().to_string()])
        .find(|text| !text.trim().is_empty())
        .unwrap_or_default();
    Span::new_styled(InlineStyle::Link)
        .with_children(vec![Span::new_text(text)])
        .with_link_target(target)
        .with_raw(SourceFormat::Html, element.raw())
}

fn list_entry_has_meaningful_content(entry: &[Paragraph]) -> bool {
    entry.iter().any(paragraph_has_meaningful_content)
}

fn is_empty_list(paragraph: &Paragraph) -> bool {
    match paragraph {
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
            entries.iter().all(|entry| entry.is_empty())
        }
        Paragraph::Checklist { items } => items.is_empty(),
        Paragraph::DefinitionList { items } => items.is_empty(),
        _ => false,
    }
}

fn paragraph_has_meaningful_content(paragraph: &Paragraph) -> bool {
    match paragraph {
        Paragraph::Text { content }
        | Paragraph::Header1 { content }
        | Paragraph::Header2 { content }
        | Paragraph::Header3 { content }
        | Paragraph::Header4 { content }
        | Paragraph::Header5 { content }
        | Paragraph::Header6 { content }
        | Paragraph::CodeBlock { content, .. } => {
            content.iter().any(|span| !span.is_content_empty())
        }
        Paragraph::Quote { children } => children.iter().any(paragraph_has_meaningful_content),
        Paragraph::Alert { .. } | Paragraph::Footnote { .. } => true,
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries
            .iter()
            .any(|nested| list_entry_has_meaningful_content(nested)),
        Paragraph::Checklist { items } => !items.is_empty(),
        Paragraph::Table { rows } => rows
            .iter()
            .any(|row| row.cells.iter().any(|cell| !cell.content.is_empty())),
        // A horizontal rule is itself the content; it is always meaningful.
        Paragraph::HorizontalRule => true,
        Paragraph::DefinitionList { items } => items.iter().any(|item| {
            item.terms
                .iter()
                .any(|term| term.iter().any(|span| !span.is_content_empty()))
                || item.definition.iter().any(paragraph_has_meaningful_content)
        }),
    }
}

struct BufferedSpanList {
    spans: Vec<Span>,
    first: bool,
    trim_end: bool,
    buffer: String,
}

impl BufferedSpanList {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            first: true,
            trim_end: false,
            buffer: String::new(),
        }
    }

    fn add_line_break(&mut self) {
        self.trim_end = true;
        self.flush();
        self.spans.push(Span::new_text("\n"));
        self.first = true;
    }

    fn add(&mut self, span: Span) {
        self.flush();
        self.first = span.ends_with_line_break();
        self.trim_end = false;
        self.spans.push(span);
    }

    fn add_text(&mut self, text: String) {
        self.trim_end = false;
        self.flush();
        self.buffer = text;
    }

    fn close(mut self) -> Vec<Span> {
        self.trim_end = true;
        self.flush();
        self.spans
    }

    fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }

        let collapsed = collapse_whitespace(&self.buffer, self.first, self.trim_end);
        let decoded = decode_html(collapsed);

        if !decoded.is_empty() {
            self.spans.push(Span::new_text(decoded));
        }

        self.buffer.clear();
        self.first = false;
    }
}

fn decode_html(input: String) -> String {
    decode_html_entities(&input).into_owned()
}

fn collapse_whitespace(input: &str, first: bool, last: bool) -> String {
    let mut slice = input;
    if first {
        slice = slice.trim_start_matches(|c: char| c.is_whitespace());
    }
    if last {
        slice = slice.trim_end_matches(|c: char| c.is_whitespace());
    }

    let mut result = String::new();
    let mut prev_space = false;

    for ch in slice.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                result.push(' ');
                prev_space = true;
            }
        } else {
            result.push(ch);
            prev_space = false;
        }
    }

    result
}

/// Decides whether a parsed `<table>` carries genuine tabular data or is merely
/// used for layout. HTML email is built almost entirely from nested layout
/// tables; treating every one as a real table buries the actual content in
/// spurious one-cell grids and spacer rows.
///
/// A table is kept only when it is *not* flagged as presentational and forms a
/// real grid: at least two rows, at least two columns, and at least one cell
/// with content.
fn is_genuine_table(start: &StartElementToken, rows: &[TableRow]) -> bool {
    // `role="presentation"` / `role="none"` is the standard, explicit signal
    // that a table exists purely for layout.
    if let Some(role) = start.attribute("role") {
        let role = role.trim();
        if role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none") {
            return false;
        }
    }

    if rows.len() < 2 {
        return false;
    }

    let columns = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    if columns < 2 {
        return false;
    }

    rows.iter().any(|row| {
        row.cells
            .iter()
            .any(|cell| cell.content.iter().any(|span| !span.is_content_empty()))
    })
}

fn has_meaningful_content(spans: &[Span]) -> bool {
    if spans.len() > 1 {
        return true;
    }

    spans
        .first()
        .map(|span| !span.children.is_empty() || !span.text.trim().is_empty())
        .unwrap_or(false)
}

fn build_span(style: InlineStyle, children: Vec<Span>, link_target: Option<String>) -> Span {
    if style == InlineStyle::Link {
        if let Some(target) = link_target {
            let trimmed = target.trim();
            if trimmed.is_empty() || trimmed == "#" {
                return collapse_link_children(children);
            }

            let mut span = Span::new_styled(InlineStyle::Link);
            span.children = children;
            if trimmed == target {
                span.link_target = Some(target);
            } else {
                span.link_target = Some(trimmed.to_string());
            }
            span.strip_redundant_link_description();
            return span;
        } else {
            return collapse_link_children(children);
        }
    }

    let mut span = Span::new_styled(style);
    span.children = children;
    span.link_target = link_target;
    span
}

fn collapse_link_children(mut children: Vec<Span>) -> Span {
    match children.len() {
        0 => Span::new_styled(InlineStyle::None),
        1 => children.pop().unwrap(),
        _ => Span::new_styled(InlineStyle::None).with_children(children),
    }
}

fn should_skip_link_span(span: &Span, had_visible_text: bool) -> bool {
    span.style == InlineStyle::Link && span.link_target.is_some() && !had_visible_text
}

/// Returns `true` for styled spans that carry no text or children. These add
/// no information and confuse round-trips through formats with no inline
/// representation for empty markers (e.g. Markdown emits `__` for an empty
/// italic).
fn should_skip_empty_styled_span(span: &Span) -> bool {
    span.style != InlineStyle::None && span.style != InlineStyle::Link && !span.has_content()
}

/// Whether a token met while reading a `<dt>` ends the term rather than being
/// flattened into it: the start of the next term or description, or the end of
/// the list itself.
fn closes_definition_term(token: &Token) -> bool {
    let Some(element) = token.as_element() else {
        return false;
    };
    let name = lowercase_name(element.name());
    match token {
        Token::EndElement(_) => matches!(name.as_str(), "dl" | "dd"),
        _ => matches!(name.as_str(), "dl" | "dt" | "dd"),
    }
}

fn lowercase_name(name: &str) -> String {
    name.chars().flat_map(|c| c.to_lowercase()).collect()
}

fn paragraph_type_for(tag: &str) -> Option<ParagraphType> {
    match tag {
        "p" => Some(ParagraphType::Text),
        "h1" => Some(ParagraphType::Header1),
        "h2" => Some(ParagraphType::Header2),
        "h3" => Some(ParagraphType::Header3),
        "h4" => Some(ParagraphType::Header4),
        "h5" => Some(ParagraphType::Header5),
        "h6" => Some(ParagraphType::Header6),
        "pre" => Some(ParagraphType::CodeBlock),
        "blockquote" => Some(ParagraphType::Quote),
        "ul" => Some(ParagraphType::UnorderedList),
        "ol" => Some(ParagraphType::OrderedList),
        _ => None,
    }
}

/// Removes the first paragraph of a container if it has the given class. It only
/// repeats what is known already.
fn remove_label(source: &str, container: &mut ParagraphBuilder, class: &str) {
    let label = container
        .children
        .first()
        .map(|child| child.borrow().range.clone());
    if let Some(label) = label {
        let label_source = &source[label.clone()];
        if label_source.starts_with('<') && classes(label_source).contains(&class) {
            container.children.remove(0);
            container.content_range.start = label.end;
        }
    }
}

/// The label of a footnote as they are written by [`write`], or `None` if the element
/// is something else.
fn read_footnote_label(start: &StartElementToken) -> Option<String> {
    let id = start.attribute("id")?;
    let id = decode_html(id.strip_prefix(FOOTNOTE_ID)?.to_string());
    (has_class(start, FOOTNOTE_CLASS) && !id.is_empty()).then(|| footnote_label(&id))
}

fn has_class(start: &StartElementToken, class: &str) -> bool {
    start
        .attribute("class")
        .is_some_and(|classes| classes.split_whitespace().any(|name| name == class))
}

/// The classes in the tag at the start of `source`.
fn classes(source: &str) -> Vec<&str> {
    let tag = &source[..source.find('>').unwrap_or(source.len())];
    let Some((_, value)) = tag.split_once("class=") else {
        return Vec::new();
    };
    let value = match value.chars().next() {
        Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
        _ => value.split_whitespace().next(),
    };
    value.unwrap_or_default().split_whitespace().collect()
}

fn strip_first_line_break(text: &mut String) {
    if text.starts_with("\r\n") {
        text.drain(..2);
    } else if text.starts_with(['\n', '\r']) {
        text.remove(0);
    }
}

fn strip_last_line_break(text: &mut String) {
    if text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
    } else if text.ends_with(['\n', '\r']) {
        text.pop();
    }
}

/// The language of a `<pre>` element. It is part of the class of the element, or of
/// the `<code>` element at its start.
fn code_language(source: &str) -> Option<String> {
    let mut rest = source.trim_start();
    for element in ["<pre", "<code"] {
        let name = rest.get(..element.len())?;
        if !name.eq_ignore_ascii_case(element) {
            return None;
        }
        let end = rest.find('>')?;
        let is_separator = |ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '=');
        let class = rest[..end]
            .split(is_separator)
            .find_map(|class| class.strip_prefix("language-"));
        if let Some(language) = class.filter(|language| !language.is_empty()) {
            return Some(decode_html(language.to_string()));
        }
        rest = rest[end + 1..].trim_start();
    }
    None
}

fn inline_style_for(tag: &str) -> Option<InlineStyle> {
    match tag {
        "b" | "strong" => Some(InlineStyle::Bold),
        "i" | "em" => Some(InlineStyle::Italic),
        "u" => Some(InlineStyle::Underline),
        "s" | "del" | "strike" => Some(InlineStyle::Strike),
        "mark" => Some(InlineStyle::Highlight),
        "code" | "tt" => Some(InlineStyle::Code),
        "a" => Some(InlineStyle::Link),
        _ => None,
    }
}

fn is_block_level(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "address"
            | "article"
            | "aside"
            | "body"
            | "details"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "main"
            | "section"
            | "summary"
            | "pre"
            | "blockquote"
            | "ul"
            | "ol"
            | "li"
            | "hr"
            | "dl"
            | "dt"
            | "dd"
            | "tr"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "td"
            | "th"
    )
}

fn should_skip_tag(tag: &str) -> bool {
    matches!(tag, "title" | "style" | "script" | "nav")
}

fn is_line_break(token: &Token) -> bool {
    match token {
        Token::StartElement(start) => is_line_break_element(&lowercase_name(start.name())),
        Token::EmptyElement(empty) => is_line_break_element(&lowercase_name(empty.name())),
        _ => false,
    }
}

fn is_line_break_element(tag: &str) -> bool {
    tag == LINE_BREAK_ELEMENT_NAME
}

fn trim_trailing_line_breaks(spans: &mut Vec<Span>) {
    trim_trailing_line_breaks_impl(spans);
}

fn trim_trailing_line_breaks_impl(spans: &mut Vec<Span>) -> bool {
    let mut trimmed_any = false;

    while let Some(last) = spans.last_mut() {
        let mut trimmed = false;

        if !last.children.is_empty() {
            trimmed |= trim_trailing_line_breaks_impl(&mut last.children);
        }

        while last.text.ends_with('\n') {
            last.text.pop();
            trimmed = true;
        }

        if last.is_content_empty() {
            if last.link_target.is_none() {
                spans.pop();
                trimmed_any = true;
                continue;
            } else {
                break;
            }
        }

        if trimmed {
            trimmed_any = true;
            continue;
        }

        break;
    }

    trimmed_any
}

fn trim_trailing_inline_whitespace(spans: &mut Vec<Span>) {
    while let Some(last) = spans.last_mut() {
        if last.style != InlineStyle::None
            || !last.children.is_empty()
            || last.link_target.is_some()
        {
            break;
        }

        let trimmed = last.text.trim_end();
        if trimmed.len() == last.text.len() {
            break;
        }

        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.text = trimmed.to_string();
            break;
        }
    }
}

/// Writes a [`Document`] as HTML markup. Tables are preserved using
/// `<table>/<tr>/<td>` markup, unlike [`crate::ftml::write`] which flattens
/// tables to paragraphs because FTML has no table syntax.
///
/// Alerts have `style` attributes, so they don't need a stylesheet.
///
/// The output is just the document body: it does not include `<!DOCTYPE>` or
/// `<html>` wrapper elements. Use [`write_document`] when a full HTML page is
/// required.
///
/// # Examples
///
/// ```
/// use tdoc::{html, Paragraph, Span, TableCell, TableRow, Document};
///
/// let table = Paragraph::new_table().with_rows(vec![
///     TableRow::new().with_cells(vec![
///         TableCell::new_header().with_content(vec![Span::new_text("Col")]),
///     ]),
/// ]);
/// let doc = Document::new().with_paragraphs(vec![table]);
///
/// let mut output = Vec::new();
/// html::write(&mut output, &doc).unwrap();
/// let html = String::from_utf8(output).unwrap();
/// assert!(html.contains("<table>"));
/// assert!(html.contains("<th>Col</th>"));
/// ```
pub fn write<W: Write>(writer: &mut W, document: &Document) -> std::io::Result<()> {
    Writer::new_html().write(writer, document)
}

/// A self-contained stylesheet embedded in [`write_document`] output. It is
/// modelled on the clean, professional look of Visual Studio Code's Markdown
/// preview: a system font stack, a centered reading column, GitHub-flavoured
/// headings, code blocks, tables, and blockquotes, plus an automatic dark mode
/// that follows the reader's `prefers-color-scheme`.
const STYLESHEET: &str = r##"
:root { color-scheme: light dark; }

body {
  font-family: -apple-system, BlinkMacSystemFont, "Segoe WPC", "Segoe UI",
    system-ui, "Ubuntu", "Droid Sans", sans-serif;
  font-size: 14px;
  line-height: 1.6;
  color: #1f2328;
  background-color: #ffffff;
  max-width: 760px;
  margin: 0 auto;
  padding: 24px 26px 64px;
  word-wrap: break-word;
}

a { color: #0969da; text-decoration: none; }
a:hover { text-decoration: underline; }

h1, h2, h3, h4, h5, h6 {
  margin-top: 24px;
  margin-bottom: 16px;
  font-weight: 600;
  line-height: 1.25;
}
h1 { font-size: 2em; padding-bottom: 0.3em; border-bottom: 1px solid #d8dee4; }
h2 { font-size: 1.5em; padding-bottom: 0.3em; border-bottom: 1px solid #d8dee4; }
h3 { font-size: 1.25em; }

body > :first-child { margin-top: 0; }

p { margin-top: 0; margin-bottom: 16px; }

ul, ol { margin-top: 0; margin-bottom: 16px; padding-left: 2em; }
li + li { margin-top: 0.25em; }
li > ul, li > ol, li > dl { margin-top: 0.25em; margin-bottom: 0; }
li:has(> input[type="checkbox"]) { list-style: none; }
li > input[type="checkbox"] { margin: 0 0.4em 0 -1.4em; vertical-align: middle; }

dl { margin-top: 0; margin-bottom: 16px; }
dt { margin-top: 16px; font-weight: 600; }
dl > dt:first-child { margin-top: 0; }
dt + dt { margin-top: 0; }
dd { margin: 0 0 0 2em; }
dd > :first-child { margin-top: 0; }
dd > :last-child { margin-bottom: 0; }

blockquote {
  margin: 0 0 16px 0;
  padding: 0 1em;
  color: #656d76;
  border-left: 0.25em solid #d0d7de;
}
blockquote > :first-child { margin-top: 0; }
blockquote > :last-child { margin-bottom: 0; }

sup { line-height: 0; }

code, tt {
  font-family: ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas,
    "Liberation Mono", monospace;
  font-size: 0.9em;
  padding: 0.2em 0.4em;
  background-color: rgba(175, 184, 193, 0.2);
  border-radius: 6px;
}

pre {
  margin-top: 0;
  margin-bottom: 16px;
  padding: 16px;
  overflow: auto;
  font-family: ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas,
    "Liberation Mono", monospace;
  font-size: 0.9em;
  line-height: 1.45;
  background-color: #f6f8fa;
  border-radius: 6px;
}
pre code, pre tt {
  padding: 0;
  font-size: inherit;
  background-color: transparent;
  border-radius: 0;
}

table {
  margin-top: 0;
  margin-bottom: 16px;
  border-collapse: collapse;
  display: block;
  width: max-content;
  max-width: 100%;
  overflow: auto;
}
th, td { padding: 6px 13px; border: 1px solid #d0d7de; }
th { font-weight: 600; }
tr:nth-child(2n) { background-color: #f6f8fa; }

mark { background-color: #fff8c5; color: inherit; }

hr { height: 0.25em; margin: 24px 0; background-color: #d0d7de; border: 0; }

img { max-width: 100%; }

@media (prefers-color-scheme: dark) {
  body { color: #e6edf3; background-color: #0d1117; }
  a { color: #4493f8; }
  h1, h2 { border-bottom-color: #30363d; }
  blockquote { color: #9198a1; border-left-color: #30363d; }
  code, tt { background-color: rgba(110, 118, 129, 0.4); }
  pre { background-color: #161b22; }
  th, td { border-color: #30363d; }
  tr:nth-child(2n) { background-color: #161b22; }
  mark { background-color: #bb8009; color: #1f2328; }
  hr { background-color: #30363d; }
}
"##;

/// The part of the stylesheet that is only there if the document has footnotes.
const FOOTNOTE_STYLESHEET: &str = r##"
.footnote { position: relative; margin-bottom: 8px; padding-left: 2.5em; font-size: 0.9em; }
.footnote > :last-child { margin-bottom: 0; }
.footnote-label { position: absolute; left: 0; margin: 0; }
"##;

/// The part of the stylesheet that is only there if the document has alerts. The colors
/// are missing.
const ALERT_STYLESHEET: &str = r##"
.markdown-alert { margin: 0 0 16px 0; padding: 0 1em; border-left: 0.25em solid var(--alert); }
.markdown-alert > :last-child { margin-bottom: 0; }
.markdown-alert-title { font-weight: 600; color: var(--alert); }
"##;

/// The rules for those classes that are used in `body`.
fn class_rules(body: &str) -> String {
    let mut rules = String::new();
    if body.contains(&format!("class=\"{FOOTNOTE_CLASS}\"")) {
        rules.push_str(FOOTNOTE_STYLESHEET);
    }
    if !body.contains(&format!("class=\"{ALERT_CLASS} ")) {
        return rules;
    }
    rules.push_str(ALERT_STYLESHEET);
    let (light, dark) = alert_colors(&AlertKind::Other(String::new()));
    let mut light = format!(".{ALERT_CLASS} {{ --alert: {light}; }}\n");
    let mut dark = format!("  .{ALERT_CLASS} {{ --alert: {dark}; }}\n");
    for kind in &AlertKind::ALL {
        let class = alert_class(kind);
        if body.contains(&format!("class=\"{ALERT_CLASS} {class}\"")) {
            let colors = alert_colors(kind);
            light.push_str(&format!(".{class} {{ --alert: {}; }}\n", colors.0));
            dark.push_str(&format!("  .{class} {{ --alert: {}; }}\n", colors.1));
        }
    }
    rules.push_str(&light);
    rules.push_str(&format!(
        "\n@media (prefers-color-scheme: dark) {{\n{dark}}}\n"
    ));
    rules
}

/// Writes a [`Document`] wrapped in a complete, styled HTML page (`<!DOCTYPE>`,
/// `<html>`, `<head>`, `<body>`). The `<head>` embeds a self-contained stylesheet
/// that gives the document the clean, professional look of Visual Studio Code's
/// Markdown preview. It has rules for alerts and footnotes only if there are any.
pub fn write_document<W: Write>(writer: &mut W, document: &Document) -> std::io::Result<()> {
    // The stylesheet knows about dark mode, `style` attributes don't.
    let body = Writer::new_html()
        .with_inline_styles(false)
        .write_to_string(document)?;
    writer.write_all(
        b"<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n\
          <meta charset=\"utf-8\" />\n\
          <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n\
          <style>",
    )?;
    writer.write_all(STYLESHEET.as_bytes())?;
    writer.write_all(class_rules(&body).as_bytes())?;
    writer.write_all(b"</style>\n</head>\n<body>\n")?;
    writer.write_all(body.as_bytes())?;
    writer.write_all(b"\n</body>\n</html>\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn skips_link_without_description() {
        let input = "<p><a href=\"https://example.com\"></a></p>";
        let document = parse(Cursor::new(input)).unwrap();

        assert!(document.paragraphs.is_empty());
    }

    #[test]
    fn keeps_link_when_description_matches_target() {
        let input = "<p><a href=\"https://example.com\">https://example.com</a></p>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.paragraph_type(), ParagraphType::Text);
        assert_eq!(paragraph.content().len(), 1);

        let span = &paragraph.content()[0];
        assert_eq!(span.style, InlineStyle::Link);
        assert_eq!(span.link_target.as_deref(), Some("https://example.com"));
        assert!(span.children.is_empty());
        assert!(span.text.is_empty());
    }

    #[test]
    fn ignores_empty_link_targets() {
        let input = "<p><a href=\"\">Example</a></p>";
        let document = parse(Cursor::new(input)).unwrap();

        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.content().len(), 1);

        let span = &paragraph.content()[0];
        assert_eq!(span.style, InlineStyle::None);
        assert!(span.link_target.is_none());
        assert_eq!(span.text, "Example");
    }

    #[test]
    fn ignores_hash_link_targets() {
        let input = "<p><a href=\"#\">Anchor label</a></p>";
        let document = parse(Cursor::new(input)).unwrap();

        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.content().len(), 1);

        let span = &paragraph.content()[0];
        assert_eq!(span.style, InlineStyle::None);
        assert!(span.link_target.is_none());
        assert_eq!(span.text, "Anchor label");
    }

    #[test]
    fn handles_link_href_with_leading_newline() {
        let input = "<p><a href=\n\"https://example.com/resource\">Example</a></p>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.content().len(), 1);

        let span = &paragraph.content()[0];
        assert_eq!(span.style, InlineStyle::Link);
        assert_eq!(
            span.link_target.as_deref(),
            Some("https://example.com/resource")
        );
    }

    #[test]
    fn trims_trailing_line_breaks_from_text_paragraphs() {
        let input = "<p>Hello<br></p>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.paragraph_type(), ParagraphType::Text);
        assert_eq!(paragraph.content().len(), 1);
        assert_eq!(paragraph.content()[0].text, "Hello");
    }

    #[test]
    fn drops_empty_paragraphs_created_by_line_breaks() {
        let input = "<p><br></p><p>World</p>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.paragraph_type(), ParagraphType::Text);
        assert_eq!(paragraph.content().len(), 1);
        assert_eq!(paragraph.content()[0].text, "World");
    }

    #[test]
    fn parses_links_inside_navigation_container() {
        let input = r#"
<div class="nav_container">
  <div class="nav_title">
    <a href="/">roblog.</a>
  </div>
  <div class="site_nav" id="site_nav">
    <ul>
      <li>
        <a href="/" class="active">
          home
        </a>
      </li>
      <li>
        <a href="/articles" class>
          articles
        </a>
      </li>
    </ul>
  </div>
</div>
"#;

        let document = parse(Cursor::new(input)).unwrap();

        let mut tokenizer = Tokenizer::new(input);
        let mut seen_links = Vec::new();
        while let Ok(token) = tokenizer.next_token() {
            if let Token::StartElement(start) = token {
                if start.name().eq_ignore_ascii_case("a") {
                    seen_links.push(start.attribute("href"));
                }
            }
        }

        assert_eq!(
            seen_links,
            vec![
                Some("/".to_string()),
                Some("/".to_string()),
                Some("/articles".to_string())
            ]
        );

        let list = document
            .paragraphs
            .iter()
            .find(|paragraph| paragraph.paragraph_type() == ParagraphType::UnorderedList)
            .expect("expected a list paragraph");

        assert_eq!(list.entries().len(), 2);

        for (entry, expected_href) in list.entries().iter().zip(["/", "/articles"]) {
            assert_eq!(entry.len(), 1);
            let text_paragraph = &entry[0];
            assert_eq!(text_paragraph.paragraph_type(), ParagraphType::Text);
            assert!(
                text_paragraph.content().iter().any(|span| {
                    span.style == InlineStyle::Link
                        && span.link_target.as_deref() == Some(expected_href)
                }),
                "expected list item to contain a link span for href '{expected_href}', got {:?}",
                text_paragraph.content()
            );
        }
    }

    #[test]
    fn parses_simple_table_with_header_row() {
        let input = "<table><thead><tr><th>Name</th><th>Age</th></tr></thead>\
                     <tbody><tr><td>Alice</td><td>30</td></tr>\
                     <tr><td>Bob</td><td>25</td></tr></tbody></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let paragraph = &document.paragraphs[0];
        assert_eq!(paragraph.paragraph_type(), ParagraphType::Table);

        let rows = paragraph.rows();
        assert_eq!(rows.len(), 3);

        assert!(rows[0].cells.iter().all(|cell| cell.is_header));
        assert_eq!(rows[0].cells[0].content[0].text, "Name");
        assert_eq!(rows[0].cells[1].content[0].text, "Age");

        assert!(rows[1].cells.iter().all(|cell| !cell.is_header));
        assert_eq!(rows[1].cells[0].content[0].text, "Alice");
        assert_eq!(rows[1].cells[1].content[0].text, "30");

        assert_eq!(rows[2].cells[0].content[0].text, "Bob");
    }

    #[test]
    fn parses_table_with_inline_styles_in_cells() {
        let input = "<table><tr><th>Col</th><th>Other</th></tr>\
                     <tr><td>hello <b>world</b></td><td>plain</td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        let table = &document.paragraphs[0];
        let data_cell = &table.rows()[1].cells[0];
        assert_eq!(data_cell.content.len(), 2);
        assert_eq!(data_cell.content[0].text, "hello ");
        assert_eq!(data_cell.content[1].style, InlineStyle::Bold);
        assert_eq!(data_cell.content[1].children[0].text, "world");
    }

    #[test]
    fn parses_table_without_explicit_tbody() {
        let input = "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        let table = &document.paragraphs[0];
        assert_eq!(table.rows().len(), 2);
        assert_eq!(table.rows()[0].cells.len(), 2);
        assert!(!table.rows()[0].cells[0].is_header);
    }

    #[test]
    fn presentational_table_is_flattened_to_paragraphs() {
        let input = "<table role=\"presentation\">\
                     <tr><td>First cell</td><td>Second cell</td></tr>\
                     <tr><td>Third cell</td><td>Fourth cell</td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert!(document
            .paragraphs
            .iter()
            .all(|paragraph| paragraph.paragraph_type() != ParagraphType::Table));
        assert_eq!(document.paragraphs.len(), 4);
        assert_eq!(document.paragraphs[0].content()[0].text, "First cell");
        assert_eq!(document.paragraphs[3].content()[0].text, "Fourth cell");
    }

    #[test]
    fn single_row_table_is_flattened_to_paragraphs() {
        // Classic admonition layout: an empty icon cell plus a content cell.
        let input = "<table><tr><td></td><td>Back up your data first.</td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        assert_eq!(document.paragraphs[0].paragraph_type(), ParagraphType::Text);
        assert_eq!(
            document.paragraphs[0].content()[0].text,
            "Back up your data first."
        );
    }

    #[test]
    fn single_column_table_is_flattened_to_paragraphs() {
        let input = "<table><tr><td>One</td></tr><tr><td>Two</td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 2);
        assert!(document
            .paragraphs
            .iter()
            .all(|paragraph| paragraph.paragraph_type() == ParagraphType::Text));
        assert_eq!(document.paragraphs[0].content()[0].text, "One");
        assert_eq!(document.paragraphs[1].content()[0].text, "Two");
    }

    #[test]
    fn layout_table_preserves_block_structure() {
        // A presentational wrapper around real block content: the table is
        // dropped, but the heading, paragraph, and list survive as distinct
        // blocks rather than being mashed into one inline blob.
        let input = "<table role=\"presentation\"><tr><td>\
                     <h2>Heading</h2>\
                     <p>Intro paragraph</p>\
                     <ul><li>First</li><li>Second</li></ul>\
                     </td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 3);
        assert_eq!(
            document.paragraphs[0].paragraph_type(),
            ParagraphType::Header2
        );
        assert_eq!(document.paragraphs[0].content()[0].text, "Heading");
        assert_eq!(document.paragraphs[1].paragraph_type(), ParagraphType::Text);
        assert_eq!(document.paragraphs[1].content()[0].text, "Intro paragraph");

        let list = &document.paragraphs[2];
        assert_eq!(list.paragraph_type(), ParagraphType::UnorderedList);
        assert_eq!(list.entries().len(), 2);
        assert_eq!(list.entries()[0][0].content()[0].text, "First");
        assert_eq!(list.entries()[1][0].content()[0].text, "Second");
    }

    #[test]
    fn empty_layout_table_is_dropped() {
        let input = "<table role=\"presentation\"><tr><td></td><td></td></tr>\
                     <tr><td></td><td></td></tr></table>";
        let document = parse(Cursor::new(input)).unwrap();

        assert!(document.paragraphs.is_empty());
    }

    #[test]
    fn parses_horizontal_rule_between_paragraphs() {
        for input in [
            "<p>A</p><hr><p>B</p>",
            "<p>A</p><hr /><p>B</p>",
            "<p>A</p><hr></hr><p>B</p>",
        ] {
            let document = parse(Cursor::new(input)).unwrap();
            assert_eq!(
                document
                    .paragraphs
                    .iter()
                    .map(|p| p.paragraph_type())
                    .collect::<Vec<_>>(),
                vec![
                    ParagraphType::Text,
                    ParagraphType::HorizontalRule,
                    ParagraphType::Text,
                ],
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn writes_horizontal_rule_as_void_element() {
        let doc = Document::new().with_paragraphs(vec![
            Paragraph::new_text().with_content(vec![Span::new_text("A")]),
            Paragraph::new_horizontal_rule(),
            Paragraph::new_text().with_content(vec![Span::new_text("B")]),
        ]);
        let mut output = Vec::new();
        write(&mut output, &doc).unwrap();
        let html = String::from_utf8(output).unwrap();
        assert_eq!(html, "<p>A</p>\n\n<hr />\n\n<p>B</p>\n");
    }

    #[test]
    fn parses_definition_list_grouping_terms_and_descriptions() {
        let input = "<dl><dt>Apple</dt><dd>Pomaceous fruit</dd><dd>A company</dd>\
                     <dt>Beta</dt><dt>β</dt><dd>Second letter</dd></dl>";
        let document = parse(Cursor::new(input)).unwrap();

        assert_eq!(document.paragraphs.len(), 1);
        let items = document.paragraphs[0].definition_items();
        assert_eq!(items.len(), 2);

        // Apple: one term, two definitions folded into separate paragraphs.
        assert_eq!(items[0].terms.len(), 1);
        assert_eq!(items[0].terms[0][0].text, "Apple");
        assert_eq!(items[0].definition.len(), 2);
        assert_eq!(items[0].definition[0].content()[0].text, "Pomaceous fruit");
        assert_eq!(items[0].definition[1].content()[0].text, "A company");

        // A term after a definition opens a new item; two terms share one
        // definition.
        assert_eq!(items[1].terms.len(), 2);
        assert_eq!(items[1].terms[0][0].text, "Beta");
        assert_eq!(items[1].terms[1][0].text, "β");
        assert_eq!(items[1].definition.len(), 1);
        assert_eq!(items[1].definition[0].content()[0].text, "Second letter");
    }

    #[test]
    fn parses_definition_term_with_block_content() {
        // HTML5 allows flow content in `<dt>`. There is nowhere for a block to
        // live inside a term, so wrappers are seen through and their text joins
        // the term instead of leaking into the description.
        let input = "<dl><dt><p>Apple</p></dt><dd>fruit</dd></dl>";
        let document = parse(Cursor::new(input)).unwrap();

        let items = document.paragraphs[0].definition_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].terms.len(), 1);
        assert_eq!(items[0].terms[0][0].text, "Apple");
        assert_eq!(items[0].definition.len(), 1);
        assert_eq!(items[0].definition[0].content()[0].text, "fruit");
    }

    #[test]
    fn parses_definition_term_with_several_blocks_and_markup() {
        // Separate blocks in one term are joined by a line break, and inline
        // markup inside a wrapper is kept.
        let document = parse(Cursor::new(
            "<dl><dt><p>Apple</p><p>Malus</p></dt><dd>fruit</dd>\
             <dt><div><b>Pear</b> tree</div></dt><dd>also fruit</dd></dl>",
        ))
        .unwrap();

        let items = document.paragraphs[0].definition_items();
        assert_eq!(items.len(), 2);

        let joined: String = items[0].terms[0].iter().map(|s| s.text.clone()).collect();
        assert_eq!(joined, "Apple\nMalus");

        assert_eq!(items[1].terms.len(), 1);
        assert_eq!(items[1].terms[0][0].style, InlineStyle::Bold);
        assert_eq!(items[1].terms[0][0].children[0].text, "Pear");
        assert_eq!(items[1].terms[0][1].text, " tree");

        // A wrapped term still round-trips through the HTML writer.
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let html = String::from_utf8(output).unwrap();
        assert_eq!(parse(Cursor::new(&html)).unwrap(), document);
    }

    #[test]
    fn parses_definition_term_wrapping_an_empty_block() {
        // Nothing meaningful in the term, so the item keeps only its
        // description rather than gaining an empty term.
        let document = parse(Cursor::new("<dl><dt><p></p></dt><dd>fruit</dd></dl>")).unwrap();
        let items = document.paragraphs[0].definition_items();
        assert_eq!(items.len(), 1);
        assert!(items[0].terms.is_empty());
        assert_eq!(items[0].definition.len(), 1);
    }

    #[test]
    fn parses_definition_description_with_block_content() {
        let input = "<dl><dt>Term</dt><dd><p>Intro</p><ul><li>one</li><li>two</li></ul></dd></dl>";
        let document = parse(Cursor::new(input)).unwrap();

        let items = document.paragraphs[0].definition_items();
        assert_eq!(items.len(), 1);
        let definition = &items[0].definition;
        assert_eq!(definition.len(), 2);
        assert_eq!(definition[0].paragraph_type(), ParagraphType::Text);
        assert_eq!(definition[1].paragraph_type(), ParagraphType::UnorderedList);
        assert_eq!(definition[1].entries().len(), 2);
    }

    #[test]
    fn writes_definition_list_as_dl_markup() {
        let doc = Document::new().with_paragraphs(vec![Paragraph::new_definition_list()
            .with_definition_items(vec![crate::DefinitionItem::new()
                .with_terms(vec![vec![Span::new_text("Apple")]])
                .with_definition(vec![
                    Paragraph::new_text().with_content(vec![Span::new_text("Pomaceous fruit")])
                ])])]);
        let mut output = Vec::new();
        write(&mut output, &doc).unwrap();
        let html = String::from_utf8(output).unwrap();
        assert_eq!(
            html,
            "<dl>\n  <dt>Apple</dt>\n  <dd>Pomaceous fruit</dd>\n</dl>\n"
        );
    }

    #[test]
    fn writes_one_dd_per_definition_however_many_blocks_it_holds() {
        // An item carries a single definition, so several `<dd>`s in the source
        // fold into one on the way out, with each block kept as its own
        // paragraph inside it.
        let input = "<dl><dt>Apple</dt><dd>Pomaceous fruit</dd><dd>A company</dd></dl>";
        let document = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let html = String::from_utf8(output).unwrap();
        assert_eq!(
            html,
            "<dl>\n  <dt>Apple</dt>\n  <dd>\n    <p>Pomaceous fruit</p>\n\n    \
             <p>A company</p>\n  </dd>\n</dl>\n"
        );

        // Folding is idempotent: re-reading the output yields the same document.
        assert_eq!(parse(Cursor::new(&html)).unwrap(), document);
    }

    #[test]
    fn writes_a_term_without_a_definition_as_an_empty_dd() {
        let input = "<dl><dt>Lonely</dt></dl>";
        let document = parse(Cursor::new(input)).unwrap();
        let mut output = Vec::new();
        write(&mut output, &document).unwrap();
        let html = String::from_utf8(output).unwrap();
        assert_eq!(html, "<dl>\n  <dt>Lonely</dt>\n  <dd></dd>\n</dl>\n");
        assert_eq!(parse(Cursor::new(&html)).unwrap(), document);
    }

    #[test]
    fn write_document_embeds_stylesheet_and_body() {
        let doc = parse(Cursor::new("<h1>Title</h1><p>Body</p>")).unwrap();

        let mut output = Vec::new();
        write_document(&mut output, &doc).unwrap();
        let html = String::from_utf8(output).unwrap();

        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<style>"));
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("</style>"));
        // The styled <head> must precede the document content in the <body>.
        let style_end = html.find("</style>").unwrap();
        let body_start = html.find("<h1>Title</h1>").unwrap();
        assert!(style_end < body_start);
        assert!(html.trim_end().ends_with("</html>"));
    }
}
