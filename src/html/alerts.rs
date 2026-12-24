//! Reading alerts as they are written by different programs.

use super::gockl::{StartElementToken, Token, Tokenizer};
use super::{classes, lowercase_name, normalize_void_element, ParagraphBuilder};
use crate::ftml::writer::{ALERT_CLASS, ALERT_TITLE_CLASS};
use crate::{AlertKind, Span};
use std::ops::Range;

struct Format {
    /// The class that all alerts have.
    class: &'static str,
    /// The class of the title. There may be a hash behind it.
    title_class: &'static str,
    /// Whether the kind is written behind the class, such as in `markdown-alert-note`.
    /// Otherwise, it is a class of its own.
    has_prefix: bool,
}

const GITHUB: Format = Format {
    class: ALERT_CLASS,
    title_class: ALERT_TITLE_CLASS,
    has_prefix: true,
};

const FORMATS: [Format; 4] = [
    GITHUB,
    // Docusaurus
    Format {
        class: "theme-admonition",
        title_class: "admonitionHeading",
        has_prefix: true,
    },
    // VitePress
    Format {
        class: "custom-block",
        title_class: "custom-block-title",
        has_prefix: false,
    },
    // MkDocs
    Format {
        class: "admonition",
        title_class: "admonition-title",
        has_prefix: false,
    },
];

/// The kinds that VitePress and MkDocs have in addition to [`AlertKind::ALL`].
const OTHER_KINDS: [&str; 10] = [
    "info", "danger", "abstract", "success", "question", "failure", "bug", "example", "quote",
    "error",
];

impl Format {
    fn find(classes: &[&str]) -> Option<&'static Self> {
        FORMATS
            .iter()
            .find(|format| classes.contains(&format.class))
    }

    /// Finds the kind of an alert with the given classes. `content` starts behind its tag.
    fn kind(&self, classes: &[&str], content: &str) -> Option<AlertKind> {
        if self.has_prefix {
            return classes
                .iter()
                .filter_map(|class| class.strip_prefix(self.class)?.strip_prefix('-'))
                .find_map(AlertKind::from_name);
        }
        let is_known = |kind: &AlertKind| match kind {
            AlertKind::Other(name) => OTHER_KINDS
                .iter()
                .any(|other| other.eq_ignore_ascii_case(name)),
            _ => true,
        };
        let kinds = || {
            classes
                .iter()
                .filter(|class| !class.starts_with(self.class))
                .filter_map(|class| AlertKind::from_name(class))
        };
        // People can add their own kinds. But these classes aren't that special, so there
        // has to be a title, too.
        kinds()
            .find(is_known)
            .or_else(|| kinds().next().filter(|_| self.title(content).is_some()))
    }

    /// The range of the title, if `content` starts with it.
    fn title(&self, content: &str) -> Option<Range<usize>> {
        let mut tokenizer = Tokenizer::new(content);
        let mut title: Option<(usize, String)> = None;
        let mut depth = 0;
        loop {
            let position = tokenizer.position();
            let token = tokenizer.next_token().map(normalize_void_element).ok()?;
            let Some((start, name)) = &title else {
                match token {
                    Token::Text(text) if text.trim().is_empty() => {}
                    Token::Comment(_) => {}
                    Token::StartElement(element) if self.is_title(&element) => {
                        title = Some((position, lowercase_name(element.name())));
                    }
                    _ => return None,
                }
                continue;
            };
            match token {
                Token::StartElement(element) if lowercase_name(element.name()) == *name => {
                    if name == "p" {
                        // Paragraphs can't be nested, so the end tag is missing.
                        return Some(*start..position);
                    }
                    depth += 1;
                }
                Token::EndElement(element) if lowercase_name(element.name()) == *name => {
                    if depth == 0 {
                        return Some(*start..tokenizer.position());
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
    }

    fn is_title(&self, element: &StartElementToken) -> bool {
        element.attribute("class").is_some_and(|classes| {
            classes.split_whitespace().any(|class| {
                class
                    .strip_prefix(self.title_class)
                    .is_some_and(|hash| hash.is_empty() || hash.starts_with('_'))
            })
        })
    }
}

/// The kind of alert that a `<div>` is. `content` starts behind its tag.
pub(super) fn kind_of(start: &StartElementToken, content: &str) -> Option<AlertKind> {
    let classes = start.attribute("class")?;
    let classes: Vec<_> = classes.split_whitespace().collect();
    Format::find(&classes)?.kind(&classes, content)
}

/// Finds out whether a `<blockquote>` is an alert, which is how they were written by
/// earlier versions.
pub(super) fn read_quote(source: &str, quote: &mut ParagraphBuilder) {
    let classes = classes(&source[quote.range.clone()]);
    if classes.contains(&GITHUB.class) {
        quote.alert = GITHUB.kind(&classes, "");
        remove_title(source, quote);
    }
}

/// Removes the title of an alert, unless it says something else than its kind.
pub(super) fn remove_title(source: &str, alert: &mut ParagraphBuilder) {
    let classes = classes(&source[alert.range.clone()]);
    let (Some(kind), Some(format)) = (&alert.alert, Format::find(&classes)) else {
        return;
    };
    let content = alert.content_range.clone();
    let Some(title) = format.title(&source[content.clone()]) else {
        return;
    };
    let end = content.start + title.end;
    let count = alert
        .children
        .iter()
        .take_while(|child| child.borrow().range.start < end)
        .count();
    let is_redundant = match &alert.children[..count] {
        [] => false,
        // There, the title can't be changed, but it may be translated.
        _ if format.class == GITHUB.class => true,
        [title] => plain_text(&title.borrow().content)
            .trim()
            .eq_ignore_ascii_case(kind.name()),
        _ => false,
    };
    if is_redundant {
        alert.children.drain(..count);
        alert.content_range.start = end;
    }
}

fn plain_text(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|span| format!("{}{}", span.text, plain_text(&span.children)))
        .collect()
}
