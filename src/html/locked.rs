//! Elements that are not to be edited: those with `contenteditable="false"`.
//!
//! They are a paragraph with nothing but a single span, which has the whole element as
//! its source, and its text as the content.

use super::gockl::{StartElementToken, Token};
use super::{is_block_level, lowercase_name, HtmlError, Parser};
use crate::{InlineStyle, Paragraph, ParagraphType, SourceFormat, Span};

/// Whether this starts a block that must not be edited. Parts of lists and tables can't be
/// locked on their own.
pub(super) fn is_locked(element: &StartElementToken) -> bool {
    let name = lowercase_name(element.name());
    is_block_level(&name)
        && !matches!(
            name.as_str(),
            "body" | "li" | "dt" | "dd" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "hr"
        )
        && element
            .attribute("contenteditable")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("false"))
}

impl Parser<'_> {
    /// Reads the rest of a locked element as a single paragraph. Returns `false`, and
    /// leaves everything as it was, if the element is never closed.
    pub(super) fn read_locked(&mut self, start: &StartElementToken) -> Result<bool, HtmlError> {
        let name = lowercase_name(start.name());
        let start_range = self.token_range.clone();
        let mut tokens = Vec::new();
        let mut depth = 1;
        while depth > 0 {
            let Ok(token) = self.pull_token() else {
                // All other tokens have been read by now.
                self.injected = tokens.into();
                self.token_range = start_range;
                return Ok(false);
            };
            match &token {
                Token::StartElement(start) if lowercase_name(start.name()) == name => depth += 1,
                Token::EndElement(end) if lowercase_name(end.name()) == name => depth -= 1,
                _ => {}
            }
            tokens.push((token, self.token_range.clone()));
        }

        let range = start_range.start..self.token_range.end;
        let content = start_range.end..self.token_range.start;
        let source = &self.source[range.clone()];
        let mut parser = Parser::new(&self.source[content.clone()]);
        parser.reads_images = true;
        let (paragraphs, _) = parser.parse()?;
        let mut lines = Vec::new();
        add_lines(&paragraphs, &mut lines);
        let mut text = lines.join("\n");
        if text.is_empty() {
            text = source.split_whitespace().collect::<Vec<_>>().join(" ");
        }

        let node = self.down(ParagraphType::Text)?;
        let mut node = node.borrow_mut();
        node.content = vec![Span::new_text("")
            .with_children(vec![Span::new_text(text)])
            .with_raw(SourceFormat::Html, source)];
        node.range = range;
        node.content_range = content;
        Ok(true)
    }
}

/// The text of an element, which is only there to be looked at.
fn add_lines(paragraphs: &[Paragraph], lines: &mut Vec<String>) {
    let mut add = |text: String| {
        let text = text.lines().map(str::trim_end);
        lines.extend(text.filter(|line| !line.is_empty()).map(str::to_string));
    };
    for paragraph in paragraphs {
        match paragraph {
            Paragraph::Table { rows } => {
                for row in rows {
                    let cells = row.cells.iter().map(|cell| text_of(&cell.content));
                    let cells: Vec<_> = cells.filter(|text| !text.trim().is_empty()).collect();
                    add(cells.join("  "));
                }
            }
            Paragraph::Checklist { items } => {
                items.iter().for_each(|item| add(text_of(&item.content)));
            }
            Paragraph::DefinitionList { items } => {
                for item in items {
                    item.terms.iter().for_each(|term| add(text_of(term)));
                    let mut inner = Vec::new();
                    add_lines(&item.definition, &mut inner);
                    add(inner.join("\n"));
                }
            }
            Paragraph::HorizontalRule => {}
            paragraph if paragraph.is_leaf() => add(text_of(paragraph.content())),
            paragraph => {
                let mut inner = Vec::new();
                add_lines(paragraph.children(), &mut inner);
                for entry in paragraph.entries() {
                    let first = inner.len();
                    add_lines(entry, &mut inner);
                    if let Some(line) = inner.get_mut(first) {
                        line.insert_str(0, "- ");
                    }
                }
                add(inner.join("\n"));
            }
        }
    }
}

fn text_of(spans: &[Span]) -> String {
    let mut output = String::new();
    for span in spans {
        let text = span.text.clone() + &text_of(&span.children);
        let target = span.link_target.as_deref();
        match (span.style, &span.raw) {
            // Without an alternative text, there's nothing to say about an image.
            (InlineStyle::Link, Some(_))
                if Some(text.as_str()) == target || text.starts_with('<') => {}
            (InlineStyle::Link, None) if text.is_empty() => {
                output.push_str(target.unwrap_or_default());
            }
            _ => output.push_str(&text),
        }
    }
    output
}
