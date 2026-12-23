//! What the formats need to bring footnotes and the references to them together.

use crate::{ChecklistItem, InlineStyle, Paragraph, Span};
use std::collections::HashMap;

/// The footnotes of a document by their label.
#[derive(Clone, Debug, Default)]
pub(crate) struct Footnotes {
    content: HashMap<String, Vec<Paragraph>>,
    /// The keys of `content` in the order of the document.
    keys: Vec<String>,
    /// The labels as they are written in the document.
    labels: HashMap<String, String>,
}

impl Footnotes {
    /// Removes all footnotes from `paragraphs`. If there are several with the same
    /// label, only the first one can be referred to.
    pub fn take_from(paragraphs: &mut Vec<Paragraph>) -> Self {
        let mut footnotes = Self::default();
        footnotes.take(paragraphs);
        footnotes
    }

    fn take(&mut self, paragraphs: &mut Vec<Paragraph>) {
        paragraphs.retain_mut(|paragraph| {
            match paragraph {
                Paragraph::Footnote { label, children } => {
                    let key = key(label);
                    let mut children = std::mem::take(children);
                    if !self.content.contains_key(&key) {
                        self.content.insert(key.clone(), Vec::new());
                        self.keys.push(key.clone());
                        self.labels.insert(key.clone(), std::mem::take(label));
                        self.take(&mut children);
                        self.content.insert(key, children);
                    }
                    return false;
                }
                Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
                    let was_empty = children.is_empty();
                    self.take(children);
                    return was_empty || !children.is_empty();
                }
                Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                    entries.iter_mut().for_each(|entry| self.take(entry));
                }
                Paragraph::DefinitionList { items } => {
                    items
                        .iter_mut()
                        .for_each(|item| self.take(&mut item.definition));
                }
                _ => {}
            }
            true
        });
    }

    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// The label of the footnote with the given [`key`].
    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels.get(key).map(String::as_str)
    }

    /// The content of the footnote with the given [`key`].
    pub fn get(&self, key: &str) -> Option<&[Paragraph]> {
        self.content.get(key).map(Vec::as_slice)
    }
}

/// What tells footnotes apart. Neither the case nor the amount of whitespace matters
/// in a label.
pub(crate) fn key(label: &str) -> String {
    let words: Vec<_> = label.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// Whether there is a footnote anywhere in `paragraphs`.
pub(crate) fn has_footnotes(paragraphs: &[Paragraph]) -> bool {
    paragraphs.iter().any(|paragraph| match paragraph {
        Paragraph::Footnote { .. } => true,
        Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
            has_footnotes(children)
        }
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
            entries.iter().any(|entry| has_footnotes(entry))
        }
        Paragraph::DefinitionList { items } => {
            items.iter().any(|item| has_footnotes(&item.definition))
        }
        _ => false,
    })
}

/// The content of a footnote for formats that don't have any, with its label in front.
pub(crate) fn children_with_label(label: &str, children: &[Paragraph]) -> Vec<Paragraph> {
    let mut children = children.to_vec();
    match children.first_mut() {
        Some(Paragraph::Text { content }) => {
            content.insert(0, Span::new_text(format!("[{label}] ")));
        }
        _ => {
            let label = Span::new_text(format!("[{label}]"));
            children.insert(0, Paragraph::new_text().with_content(vec![label]));
        }
    }
    children
}

/// Calls `f` for all spans in the order of the document, for each of them before its
/// children.
pub(crate) fn visit_spans_mut(paragraphs: &mut [Paragraph], f: &mut dyn FnMut(&mut Span)) {
    fn in_spans(spans: &mut [Span], f: &mut dyn FnMut(&mut Span)) {
        for span in spans {
            f(span);
            in_spans(&mut span.children, f);
        }
    }
    fn in_items(items: &mut [ChecklistItem], f: &mut dyn FnMut(&mut Span)) {
        for item in items {
            in_spans(&mut item.content, f);
            in_items(&mut item.children, f);
        }
    }

    for paragraph in paragraphs {
        match paragraph {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content }
            | Paragraph::CodeBlock { content, .. } => in_spans(content, f),
            Paragraph::Quote { children }
            | Paragraph::Alert { children, .. }
            | Paragraph::Footnote { children, .. } => visit_spans_mut(children, f),
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                for entry in entries {
                    visit_spans_mut(entry, f);
                }
            }
            Paragraph::Checklist { items } => in_items(items, f),
            Paragraph::Table { rows } => {
                for cell in rows.iter_mut().flat_map(|row| &mut row.cells) {
                    in_spans(&mut cell.content, f);
                }
            }
            Paragraph::DefinitionList { items } => {
                for item in items {
                    item.terms.iter_mut().for_each(|term| in_spans(term, f));
                    visit_spans_mut(&mut item.definition, f);
                }
            }
            Paragraph::HorizontalRule => {}
        }
    }
}

/// Whether a span refers to a footnote.
pub(crate) fn is_reference(span: &Span) -> bool {
    span.style == InlineStyle::Footnote
}
