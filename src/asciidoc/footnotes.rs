//! Footnotes are written where they are referred to for the first time in AsciiDoc, but
//! are paragraphs of their own in the document.
//!
//! In between, a footnote is a span whose children are its content. The ID, if there is
//! one, is the link target.

use super::flatten_paragraphs;
use crate::footnotes::{is_reference, key, visit_spans_mut, Footnotes};
use crate::{Paragraph, Span};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// Moves the content of all footnotes to the end of the document.
pub(super) fn extract(paragraphs: &mut Vec<Paragraph>) {
    // The IDs are used as labels. All other footnotes have numbers.
    let mut labels = HashSet::new();
    visit_spans_mut(paragraphs, &mut |span| {
        if let (true, Some(id)) = (is_reference(span), &span.link_target) {
            labels.insert(key(id));
        }
    });

    let mut footnotes = Vec::new();
    extract_from(paragraphs, &mut labels, &mut footnotes);
    // There may be footnotes in the footnotes.
    let mut idx = 0;
    while idx < footnotes.len() {
        let mut footnote = [footnotes[idx].clone()];
        extract_from(&mut footnote, &mut labels, &mut footnotes);
        let [footnote] = footnote;
        footnotes[idx] = footnote;
        idx += 1;
    }
    paragraphs.append(&mut footnotes);
}

fn extract_from(
    paragraphs: &mut [Paragraph],
    labels: &mut HashSet<String>,
    footnotes: &mut Vec<Paragraph>,
) {
    visit_spans_mut(paragraphs, &mut |span| {
        if !is_reference(span) || span.is_content_empty() && span.link_target.is_none() {
            return;
        }
        let content = std::mem::take(&mut span.children);
        span.text = span.link_target.take().unwrap_or_else(|| {
            let label = (footnotes.len() + 1..)
                .map(|number| number.to_string())
                .find(|number| !labels.contains(number))
                .unwrap_or_default();
            labels.insert(label.clone());
            label
        });
        if !content.is_empty() {
            let is_visible = |span: &Span| {
                span.has_content() || span.link_target.is_some() || span.raw.is_some()
            };
            let content: Vec<_> = content.into_iter().filter(is_visible).collect();
            let mut footnote = Paragraph::new_footnote(&span.text);
            if !content.is_empty() {
                footnote.add_child(Paragraph::new_text().with_content(content));
            }
            footnotes.push(footnote);
        }
    });
}

/// Moves the content of all footnotes to where they are referred to. Those that nothing
/// refers to are left out.
pub(super) fn insert(paragraphs: &[Paragraph]) -> Cow<'_, [Paragraph]> {
    let mut output = paragraphs.to_vec();
    let footnotes = Footnotes::take_from(&mut output);
    let mut counts: HashMap<String, usize> = HashMap::new();
    visit_spans_mut(&mut output, &mut |span| {
        if is_reference(span) {
            *counts.entry(key(&span.text)).or_default() += 1;
        }
    });
    if counts.is_empty() && footnotes.keys().is_empty() {
        return Cow::Borrowed(paragraphs);
    }

    let mut ids: HashMap<String, String> = HashMap::new();
    visit_spans_mut(&mut output, &mut |span| {
        if !is_reference(span) {
            return;
        }
        let key = key(&span.text);
        let is_number = key.chars().all(|ch| ch.is_ascii_digit());
        let content = footnotes.get(&key);
        if content.is_some() && is_number && counts[&key] == 1 {
            span.children = content_of(&key, &footnotes, &mut HashSet::new());
            return;
        }
        if let Some(id) = ids.get(&key) {
            span.link_target = Some(id.clone());
            return;
        }
        let id = unique_id(&span.text, &ids);
        ids.insert(key.clone(), id.clone());
        span.link_target = Some(id);
        if content.is_some() {
            span.children = content_of(&key, &footnotes, &mut HashSet::new());
        }
    });
    Cow::Owned(output)
}

fn unique_id(label: &str, ids: &HashMap<String, String>) -> String {
    let is_valid = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-');
    let base = label.replace(|ch| !is_valid(ch), "-");
    let mut id = base.clone();
    let mut number = 2;
    while ids.values().any(|other| *other == id) {
        id = format!("{base}-{number}");
        number += 1;
    }
    id
}

/// The content of a footnote on a single line. There can't be any footnotes in there, so
/// they are put in parentheses. `seen` are those that are already there: repeating them
/// could go on forever, or take very long if many footnotes refer to each other.
fn content_of(key: &str, footnotes: &Footnotes, seen: &mut HashSet<String>) -> Vec<Span> {
    let mut children = footnotes.get(key).unwrap_or_default().to_vec();
    seen.insert(key.to_string());
    visit_spans_mut(&mut children, &mut |span| {
        if !is_reference(span) {
            return;
        }
        let key = self::key(&span.text);
        let mut content = Vec::new();
        if !seen.contains(&key) && footnotes.get(&key).is_some() {
            content.push(Span::new_text(" ("));
            content.extend(content_of(&key, footnotes, seen));
            content.push(Span::new_text(")"));
        }
        *span = Span::new_text("").with_children(content);
    });

    let mut output = Vec::new();
    flatten_paragraphs(children, None, &mut output);
    let mut paragraph = [Paragraph::new_text().with_content(output)];
    visit_spans_mut(&mut paragraph, &mut |span| {
        span.text = span.text.replace('\n', " ");
    });
    let [paragraph] = paragraph;
    if paragraph.content().is_empty() {
        // Without any children, this would be another reference to the footnote.
        return vec![Span::new_text("")];
    }
    paragraph.content().to_vec()
}
