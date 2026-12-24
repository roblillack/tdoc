//! Reading alerts as they are written by different programs.

use super::gockl::{StartElementToken, Token, Tokenizer};
use super::{has_class, lowercase_name, normalize_void_element, ParagraphBuilder};
use crate::ftml::writer::{ALERT_CLASS, ALERT_TITLE_CLASS};
use crate::{AlertKind, Span};
use std::ops::Range;

/// How a program writes alerts.
#[derive(Debug)]
pub(super) struct Format {
    /// The class that all alerts have.
    class: &'static str,
    kind: KindSource,
    /// The class of the title. There may be a hash behind it.
    title_class: &'static str,
    /// Whether the title is always the kind, even if it is another word for it, e.g.
    /// because it is translated.
    has_fixed_title: bool,
}

/// What tells the kind of an alert.
#[derive(Debug, PartialEq)]
enum KindSource {
    /// What follows the class that all alerts have, such as in `markdown-alert-note`.
    Suffix,
    /// The same, but it has to be one of [`AlertKind::ALL`]. There are other classes that
    /// start in the same way.
    KnownSuffix,
    /// Like `KnownSuffix`, but the class that all alerts have is missing.
    OnlySuffix,
    /// Another class.
    Class,
    /// The attribute with this name.
    Attribute(&'static str),
}

const ASCIIDOCTOR_CLASS: &str = "admonitionblock";
const QUARTO_CLASS: &str = "callout";

/// The first one that matches is used.
const FORMATS: [Format; 9] = [
    // GitHub, and this crate. We used to write a `<blockquote>`.
    //
    // <div class="markdown-alert markdown-alert-note">
    //   <p class="markdown-alert-title"><svg>…</svg>Note</p>
    //   <p>Text</p>
    // </div>
    Format {
        class: ALERT_CLASS,
        kind: KindSource::Suffix,
        title_class: ALERT_TITLE_CLASS,
        has_fixed_title: true,
    },
    // pulldown-cmark. There is no title.
    //
    // <blockquote class="markdown-alert-note">
    //   <p>Text</p>
    // </blockquote>
    Format {
        class: ALERT_CLASS,
        kind: KindSource::OnlySuffix,
        title_class: ALERT_TITLE_CLASS,
        has_fixed_title: true,
    },
    // mdBook
    //
    // <blockquote class="blockquote-tag blockquote-tag-note">
    //   <p class="blockquote-tag-title"><svg>…</svg>Note</p>
    //   <p>Text</p>
    // </blockquote>
    Format {
        class: "blockquote-tag",
        kind: KindSource::Suffix,
        title_class: "blockquote-tag-title",
        has_fixed_title: true,
    },
    // Docusaurus
    //
    // <div class="theme-admonition theme-admonition-note admonition_o5H7 alert alert--secondary">
    //   <div class="admonitionHeading_FzoX"><span class="admonitionIcon_rXq6">…</span>note</div>
    //   <div class="admonitionContent_Knsx"><p>Text</p></div>
    // </div>
    Format {
        class: "theme-admonition",
        kind: KindSource::Suffix,
        title_class: "admonitionHeading",
        has_fixed_title: false,
    },
    // Obsidian. Its plugins may add the classes of other formats.
    //
    // <div data-callout-metadata="" data-callout-fold="" data-callout="note" class="callout">
    //   <div class="callout-title">
    //     <div class="callout-icon">…</div>
    //     <div class="callout-title-inner">Note</div>
    //   </div>
    //   <div class="callout-content"><p>Text</p></div>
    // </div>
    Format {
        class: "callout",
        kind: KindSource::Attribute("data-callout"),
        title_class: "callout-title",
        has_fixed_title: false,
    },
    // Quarto. If there is a custom title, the kind is in front of it for screen readers.
    //
    // <div class="callout callout-style-default callout-note callout-titled">
    //   <div class="callout-header d-flex align-content-center">
    //     <div class="callout-icon-container"><i class="callout-icon"></i></div>
    //     <div class="callout-title-container flex-fill">Note</div>
    //   </div>
    //   <div class="callout-body-container callout-body"><p>Text</p></div>
    // </div>
    Format {
        class: QUARTO_CLASS,
        kind: KindSource::KnownSuffix,
        title_class: "callout-header",
        has_fixed_title: false,
    },
    // VitePress
    //
    // <div class="note custom-block">
    //   <p class="custom-block-title">NOTE</p>
    //   <p>Text</p>
    // </div>
    Format {
        class: "custom-block",
        kind: KindSource::Class,
        title_class: "custom-block-title",
        has_fixed_title: false,
    },
    // Asciidoctor. The first cell may have an icon instead. A custom title is in the
    // second one.
    //
    // <div class="admonitionblock note">
    //   <table>
    //     <tr>
    //       <td class="icon"><div class="title">Note</div></td>
    //       <td class="content">Text</td>
    //     </tr>
    //   </table>
    // </div>
    Format {
        class: ASCIIDOCTOR_CLASS,
        kind: KindSource::Class,
        title_class: "icon",
        has_fixed_title: true,
    },
    // MkDocs, Python-Markdown, and Sphinx
    //
    // <div class="admonition note">
    //   <p class="admonition-title">Note</p>
    //   <p>Text</p>
    // </div>
    Format {
        class: "admonition",
        kind: KindSource::Class,
        title_class: "admonition-title",
        has_fixed_title: false,
    },
];

/// The kinds that VitePress and MkDocs have in addition to [`AlertKind::ALL`].
const OTHER_KINDS: [&str; 10] = [
    "info", "danger", "abstract", "success", "question", "failure", "bug", "example", "quote",
    "error",
];

impl Format {
    /// Finds the kind of an alert, if `start` is the start of one in this format.
    /// `content` is what follows.
    fn kind(&self, start: &StartElementToken, content: &str) -> Option<AlertKind> {
        let classes = start.attribute("class")?;
        let classes = classes.split_whitespace();
        let has_class = classes.clone().any(|class| class == self.class);
        if has_class == (self.kind == KindSource::OnlySuffix) {
            return None;
        }
        let mut suffixes = classes
            .clone()
            .filter_map(|class| class.strip_prefix(self.class)?.strip_prefix('-'))
            .filter_map(AlertKind::from_name);
        match self.kind {
            KindSource::Suffix => suffixes.next(),
            KindSource::KnownSuffix | KindSource::OnlySuffix => {
                suffixes.find(|kind| AlertKind::ALL.contains(kind))
            }
            KindSource::Attribute(name) => AlertKind::from_name(start.attribute(name)?.trim()),
            KindSource::Class => {
                let is_known = |kind: &AlertKind| match kind {
                    AlertKind::Other(name) => OTHER_KINDS
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(name)),
                    _ => true,
                };
                let mut kinds = classes
                    .filter(|class| !class.starts_with(self.class))
                    .filter_map(AlertKind::from_name);
                // People can add their own kinds. But these classes aren't that special, so
                // there has to be a title, too.
                kinds.clone().find(is_known).or_else(|| {
                    let has_title = self.title(content).is_some();
                    kinds.next().filter(|_| has_title)
                })
            }
        }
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
                    // Tables may be there for the layout only.
                    Token::StartElement(element)
                        if matches!(
                            lowercase_name(element.name()).as_str(),
                            "table" | "tbody" | "tr"
                        ) => {}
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

/// Finds out which kind of alert an element is, and who wrote it. `content` is what
/// follows its start tag.
pub(super) fn find(
    start: &StartElementToken,
    content: &str,
) -> Option<(AlertKind, &'static Format)> {
    FORMATS
        .iter()
        .find_map(|format| Some((format.kind(start, content)?, format)))
}

/// Finds out whether a `<blockquote>` is an alert.
pub(super) fn read_quote(source: &str, quote: &mut ParagraphBuilder) {
    let mut tokenizer = Tokenizer::new(&source[quote.range.clone()]);
    if let Ok(Token::StartElement(start)) = tokenizer.next_token() {
        quote.alert = find(&start, &source[quote.content_range.clone()]);
        remove_title(source, quote);
    }
}

/// Removes the title of an alert, unless it says something else than its kind.
pub(super) fn remove_title(source: &str, alert: &mut ParagraphBuilder) {
    let Some((kind, format)) = &alert.alert else {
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
        _ if format.has_fixed_title => true,
        [title] => letters(&plain_text(&title.borrow().content)) == letters(kind.name()),
        _ => false,
    };
    if is_redundant {
        alert.children.drain(..count);
        alert.content_range.start = end;
    }
}

/// Whether the table at `position` is not a part of the text, but there for the layout of
/// the alert around it.
pub(super) fn is_layout_table(source: &str, alert: &ParagraphBuilder, position: usize) -> bool {
    let is_asciidoctor = matches!(&alert.alert, Some((_, f)) if f.class == ASCIIDOCTOR_CLASS);
    is_asciidoctor
        && source[alert.content_range.start..position]
            .trim()
            .is_empty()
}

/// Whether an element repeats the kind of the alert for screen readers.
pub(super) fn is_hidden_kind(start: &StartElementToken, alert: &ParagraphBuilder) -> bool {
    matches!(&alert.alert, Some((_, format)) if format.class == QUARTO_CLASS)
        && has_class(start, "screen-reader-only")
}

/// The letters and digits in lower case, because `seealso` has the title "See also".
fn letters(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn plain_text(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|span| format!("{}{}", span.text, plain_text(&span.children)))
        .collect()
}
