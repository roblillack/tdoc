//! Inline styling primitives used by paragraphs.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Available inline styles that can be applied to [`Span`] nodes.
pub enum InlineStyle {
    /// Unstyled text.
    None,
    /// Bold emphasis.
    Bold,
    /// Italic emphasis.
    Italic,
    /// Highlighted text (e.g. `<mark>`).
    Highlight,
    /// Underlined text.
    Underline,
    /// Strikethrough text.
    Strike,
    /// Hyperlink (`<a>`).
    Link,
    /// Inline code.
    Code,
    /// A reference to a footnote. The text is the label of the
    /// [`Paragraph::Footnote`](crate::Paragraph::Footnote) it refers to.
    Footnote,
}

impl fmt::Display for InlineStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            InlineStyle::None => "text",
            InlineStyle::Bold => "bold",
            InlineStyle::Italic => "italic",
            InlineStyle::Underline => "underline",
            InlineStyle::Strike => "striked",
            InlineStyle::Highlight => "highlight",
            InlineStyle::Link => "link",
            InlineStyle::Code => "code",
            InlineStyle::Footnote => "footnote",
        };
        write!(f, "{}", s)
    }
}

/// The format of a piece of [`RawSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SourceFormat {
    /// Markdown, including HTML inside of a Markdown document.
    Markdown,
    /// HTML.
    Html,
    /// AsciiDoc.
    AsciiDoc,
}

/// The source of a [`Span`] that says more than the document model can express.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RawSource {
    /// The format the source is written in.
    pub format: SourceFormat,
    /// The source, exactly as it has to be written.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
/// Inline-level node that holds styled or plain text content.
///
/// Spans can either contain literal text, nested spans (for composite styling),
/// or a combination of both. When `style` is [`InlineStyle::Link`], the optional
/// `link_target` is populated with the URL.
///
/// # Examples
///
/// ```
/// use tdoc::{InlineStyle, Span};
///
/// let plain = Span::new_text("plain text");
/// let link = Span::new_styled(InlineStyle::Link)
///     .with_children(vec![Span::new_text("The Book")])
///     .with_link_target("https://example.test");
///
/// assert_eq!(plain.text, "plain text");
/// assert_eq!(link.link_target.as_deref(), Some("https://example.test"));
/// ```
pub struct Span {
    pub style: InlineStyle,
    pub text: String,
    pub link_target: Option<String>,
    pub children: Vec<Span>,
    /// Set if this stands for markup that has no equivalent in the document
    /// model, such as an image or an HTML tag in a Markdown document. The writer
    /// of the same format writes this instead of the content, which is merely
    /// what the span looks like everywhere else. Changing the content without
    /// removing the source has no effect in that case, so editors should treat
    /// such a span as a unit.
    pub raw: Option<Box<RawSource>>,
}

impl Span {
    /// Creates an unstyled span that owns the provided text.
    pub fn new_text(text: impl Into<String>) -> Self {
        Self {
            style: InlineStyle::None,
            text: text.into(),
            link_target: None,
            children: Vec::new(),
            raw: None,
        }
    }

    /// Creates a span with the given style and no text or children.
    pub fn new_styled(style: InlineStyle) -> Self {
        Self {
            style,
            text: String::new(),
            link_target: None,
            children: Vec::new(),
            raw: None,
        }
    }

    /// Creates a reference to the footnote with the given label.
    ///
    /// ```
    /// use tdoc::{InlineStyle, Span};
    ///
    /// let reference = Span::new_footnote("1");
    /// assert_eq!(reference.style, InlineStyle::Footnote);
    /// assert_eq!(reference.text, "1");
    /// ```
    pub fn new_footnote(label: impl Into<String>) -> Self {
        Self::new_styled(InlineStyle::Footnote).with_text(label)
    }

    /// Replaces the child spans, returning the updated span.
    pub fn with_children(mut self, children: Vec<Span>) -> Self {
        self.children = children;
        self
    }

    /// Replaces the span's text content, returning the updated span.
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    /// Returns `true` when the span has either direct text or child spans.
    pub fn has_content(&self) -> bool {
        !self.text.is_empty() || !self.children.is_empty()
    }

    /// Returns `true` when the span has neither text nor child spans.
    pub fn is_content_empty(&self) -> bool {
        self.text.is_empty() && self.children.is_empty()
    }

    /// Sets the link target for [`InlineStyle::Link`] spans.
    pub fn with_link_target(mut self, target: impl Into<String>) -> Self {
        self.link_target = Some(target.into());
        self
    }

    /// Sets the source of the span, returning the updated span.
    pub fn with_raw(mut self, format: SourceFormat, text: impl Into<String>) -> Self {
        self.raw = Some(Box::new(RawSource {
            format,
            text: text.into(),
        }));
        self
    }

    /// Returns the source of the span if there is any in the given format.
    pub fn raw_source(&self, format: SourceFormat) -> Option<&str> {
        self.raw
            .as_deref()
            .filter(|raw| raw.format == format)
            .map(|raw| raw.text.as_str())
    }

    /// Removes redundant link descriptions when they match the target URL.
    pub fn strip_redundant_link_description(&mut self) {
        if self.style != InlineStyle::Link {
            return;
        }

        let Some(target) = self.link_target.as_ref() else {
            return;
        };

        if !target.contains(':') {
            return;
        }

        let mut description = String::new();
        self.collect_visible_text(&mut description);

        if description.trim() == target.trim() {
            self.text.clear();
            self.children.clear();
        }
    }

    fn collect_visible_text(&self, buffer: &mut String) {
        if !self.text.is_empty() {
            buffer.push_str(&self.text);
        }
        for child in &self.children {
            child.collect_visible_text(buffer);
        }
    }

    /// Returns `true` when the span's text or last descendant ends with whitespace.
    pub fn ends_with_whitespace(&self) -> bool {
        fn last_char(span: &Span) -> Option<char> {
            for child in span.children.iter().rev() {
                if let Some(ch) = last_char(child) {
                    return Some(ch);
                }
            }
            span.text.chars().next_back()
        }

        last_char(self)
            .map(|ch| ch.is_whitespace())
            .unwrap_or(false)
    }

    /// Returns `true` if the span's text or last descendant ends with `\n`.
    pub fn ends_with_line_break(&self) -> bool {
        if !self.children.is_empty() {
            if let Some(last) = self.children.last() {
                return last.ends_with_line_break();
            }
        }
        !self.text.is_empty() && self.text.ends_with('\n')
    }

    /// Computes the visible width of the span by counting Unicode scalar values.
    pub fn width(&self) -> usize {
        let text_width = self.text.chars().count();
        let children_width: usize = self.children.iter().map(|c| c.width()).sum();
        text_width + children_width
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.children.is_empty() {
            write!(f, "[{}:", self.style)?;
            for child in &self.children {
                write!(f, "{}", child)?;
            }
            write!(f, "]")
        } else {
            write!(f, "'{}'", self.text)
        }
    }
}

#[cfg(any(feature = "markdown", feature = "asciidoc"))]
fn is_mergeable_style(style: InlineStyle) -> bool {
    matches!(
        style,
        InlineStyle::Bold
            | InlineStyle::Italic
            | InlineStyle::Strike
            | InlineStyle::Underline
            | InlineStyle::Highlight
    )
}

#[cfg(any(feature = "markdown", feature = "asciidoc"))]
/// Recursively merges adjacent sibling spans that share the same emphasis
/// style so the serializer never emits colliding delimiters (see
/// [`is_mergeable_style`]).
pub(crate) fn merge_adjacent_spans(spans: &[Span]) -> Vec<Span> {
    let mut result: Vec<Span> = Vec::with_capacity(spans.len());

    for span in spans {
        let mut span = span.clone();
        if !span.children.is_empty() {
            span.children = merge_adjacent_spans(&span.children);
        }

        if let Some(prev) = result.last_mut() {
            if is_mergeable_style(span.style)
                && prev.style == span.style
                && prev.link_target == span.link_target
            {
                // Fold this span's content onto the previous one, then re-merge
                // in case the join created a new adjacency at the seam.
                move_content_into(prev, &mut span);
                prev.children = merge_adjacent_spans(&prev.children);
                continue;
            }
        }

        result.push(span);
    }

    result
}

#[cfg(any(feature = "markdown", feature = "asciidoc"))]
/// Moves the content (direct text and children) of `span` into `target`,
/// normalizing `target` so all of its content lives in `children`.
fn move_content_into(target: &mut Span, span: &mut Span) {
    if !target.text.is_empty() {
        let text = std::mem::take(&mut target.text);
        target.children.insert(0, Span::new_text(text));
    }
    if !span.text.is_empty() {
        target
            .children
            .push(Span::new_text(std::mem::take(&mut span.text)));
    }
    target.children.append(&mut span.children);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_span_display() {
        let span = Span::new_text("test");
        assert_eq!(format!("{}", span), "'test'");

        let bold_span =
            Span::new_styled(InlineStyle::Bold).with_children(vec![Span::new_text("bold text")]);
        assert_eq!(format!("{}", bold_span), "[bold:'bold text']");
    }

    #[test]
    fn test_ends_with_line_break() {
        let span = Span::new_text("test\n");
        assert!(span.ends_with_line_break());

        let span = Span::new_text("test");
        assert!(!span.ends_with_line_break());
    }

    #[test]
    fn test_width() {
        let span = Span::new_text("test");
        assert_eq!(span.width(), 4);

        let bold_span =
            Span::new_styled(InlineStyle::Bold).with_children(vec![Span::new_text("hi")]);
        assert_eq!(bold_span.width(), 2);
    }
}
