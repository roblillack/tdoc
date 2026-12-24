//! Paragraph primitives that make up the [`Document`](crate::Document) tree.

use crate::metadata::Metadata;
use crate::{InlineStyle, SourceFormat, Span};
use std::borrow::Cow;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The structural role a [`Paragraph`] plays within a document.
pub enum ParagraphType {
    /// A plain text paragraph.
    Text,
    /// A level-1 heading (`<h1>`).
    Header1,
    /// A level-2 heading (`<h2>`).
    Header2,
    /// A level-3 heading (`<h3>`).
    Header3,
    /// A level-4 heading (`<h4>`).
    Header4,
    /// A level-5 heading (`<h5>`).
    Header5,
    /// A level-6 heading (`<h6>`).
    Header6,
    /// A preformatted code block (`<pre>`).
    CodeBlock,
    /// An ordered list (`<ol>`) paragraph.
    OrderedList,
    /// An unordered (bulleted) list (`<ul>`).
    UnorderedList,
    /// A checklist (`<ul>` with checkbox items).
    Checklist,
    /// A block quote (`<blockquote>`).
    Quote,
    /// An alert, such as a note or a warning. It is a `<div>` in HTML.
    Alert,
    /// A tabular data block (`<table>`).
    Table,
    /// A horizontal rule / thematic break (`<hr>`).
    HorizontalRule,
    /// A definition list (`<dl>`) pairing terms with their descriptions.
    DefinitionList,
    /// A footnote. It is an `<aside>` in HTML.
    Footnote,
}

impl fmt::Display for ParagraphType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ParagraphType::Text => "Text",
            ParagraphType::Header1 => "Header Lvl 1",
            ParagraphType::Header2 => "Header Lvl 2",
            ParagraphType::Header3 => "Header Lvl 3",
            ParagraphType::Header4 => "Header Lvl 4",
            ParagraphType::Header5 => "Header Lvl 5",
            ParagraphType::Header6 => "Header Lvl 6",
            ParagraphType::CodeBlock => "Code Block",
            ParagraphType::OrderedList => "Ordered List",
            ParagraphType::UnorderedList => "Unordered List",
            ParagraphType::Checklist => "Checklist",
            ParagraphType::Quote => "Quote",
            ParagraphType::Alert => "Alert",
            ParagraphType::Table => "Table",
            ParagraphType::HorizontalRule => "Horizontal Rule",
            ParagraphType::DefinitionList => "Definition List",
            ParagraphType::Footnote => "Footnote",
        };
        write!(f, "{}", s)
    }
}

impl ParagraphType {
    /// Returns `true` if paragraphs of this type cannot contain child paragraphs.
    pub fn is_leaf(&self) -> bool {
        matches!(
            self,
            ParagraphType::Text
                | ParagraphType::Header1
                | ParagraphType::Header2
                | ParagraphType::Header3
                | ParagraphType::Header4
                | ParagraphType::Header5
                | ParagraphType::Header6
                | ParagraphType::CodeBlock
                | ParagraphType::HorizontalRule
        )
    }

    /// Returns the level of a heading, from 1 to 6.
    pub fn heading_level(&self) -> Option<u8> {
        match self {
            ParagraphType::Header1 => Some(1),
            ParagraphType::Header2 => Some(2),
            ParagraphType::Header3 => Some(3),
            ParagraphType::Header4 => Some(4),
            ParagraphType::Header5 => Some(5),
            ParagraphType::Header6 => Some(6),
            _ => None,
        }
    }

    /// Returns the canonical HTML tag used when serializing this paragraph type.
    pub fn html_tag(&self) -> &'static str {
        match self {
            ParagraphType::Text => "p",
            ParagraphType::Header1 => "h1",
            ParagraphType::Header2 => "h2",
            ParagraphType::Header3 => "h3",
            ParagraphType::Header4 => "h4",
            ParagraphType::Header5 => "h5",
            ParagraphType::Header6 => "h6",
            ParagraphType::CodeBlock => "pre",
            ParagraphType::OrderedList => "ol",
            ParagraphType::UnorderedList => "ul",
            ParagraphType::Checklist => "ul",
            ParagraphType::Quote => "blockquote",
            ParagraphType::Alert => "div",
            ParagraphType::Table => "table",
            ParagraphType::HorizontalRule => "hr",
            ParagraphType::DefinitionList => "dl",
            ParagraphType::Footnote => "aside",
        }
    }

    /// Attempts to map an HTML tag back to a [`ParagraphType`].
    pub fn from_html_tag(tag: &str) -> Option<Self> {
        match tag {
            "p" => Some(ParagraphType::Text),
            "h1" => Some(ParagraphType::Header1),
            "h2" => Some(ParagraphType::Header2),
            "h3" => Some(ParagraphType::Header3),
            "h4" => Some(ParagraphType::Header4),
            "h5" => Some(ParagraphType::Header5),
            "h6" => Some(ParagraphType::Header6),
            "pre" => Some(ParagraphType::CodeBlock),
            "ol" => Some(ParagraphType::OrderedList),
            "ul" => Some(ParagraphType::UnorderedList),
            "blockquote" => Some(ParagraphType::Quote),
            "table" => Some(ParagraphType::Table),
            "hr" => Some(ParagraphType::HorizontalRule),
            "dl" => Some(ParagraphType::DefinitionList),
            _ => None,
        }
    }

    /// Returns `true` if the current paragraph type can be closed by the
    /// provided closing type (derived from the tag name).
    pub fn matches_closing_tag(self, closing: ParagraphType) -> bool {
        if self == closing {
            return true;
        }

        matches!(
            (self, closing),
            (ParagraphType::Checklist, ParagraphType::UnorderedList)
        )
    }
}

/// The kinds of alerts.
///
/// Alerts are written as `> [!NOTE]` in Markdown, and called admonitions in AsciiDoc.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
    /// Any other kind. Some programs have more of them, or let people add their own.
    /// Use [`AlertKind::from_name`] to get one, which makes sure that the name is
    /// valid and in upper case.
    Other(String),
}

impl AlertKind {
    /// The kinds that are supported by most programs.
    pub const ALL: [AlertKind; 5] = [
        AlertKind::Note,
        AlertKind::Tip,
        AlertKind::Important,
        AlertKind::Warning,
        AlertKind::Caution,
    ];

    /// Finds the kind with the given name, regardless of its case. Names consist of
    /// ASCII letters, digits and hyphens. Returns `None` for everything else.
    ///
    /// ```
    /// use tdoc::AlertKind;
    ///
    /// assert_eq!(AlertKind::from_name("tip"), Some(AlertKind::Tip));
    /// assert_eq!(AlertKind::from_name("Bug").unwrap().name(), "BUG");
    /// assert_eq!(AlertKind::from_name("a b"), None);
    /// ```
    pub fn from_name(name: &str) -> Option<Self> {
        let is_valid = |ch: char| ch.is_ascii_alphanumeric() || ch == '-';
        if name.is_empty() || !name.chars().all(is_valid) {
            return None;
        }
        let name = name.to_ascii_uppercase();
        let known = Self::ALL.into_iter().find(|kind| kind.name() == name);
        Some(known.unwrap_or(AlertKind::Other(name)))
    }

    /// The name in upper case, such as `NOTE`.
    pub fn name(&self) -> &str {
        match self {
            AlertKind::Note => "NOTE",
            AlertKind::Tip => "TIP",
            AlertKind::Important => "IMPORTANT",
            AlertKind::Warning => "WARNING",
            AlertKind::Caution => "CAUTION",
            AlertKind::Other(name) => name,
        }
    }

    /// The name as it is shown to people, such as `Note`.
    pub fn title(&self) -> String {
        let name = self.name();
        let mut chars = name.chars();
        chars.next().map_or_else(String::new, |first| {
            first
                .to_uppercase()
                .chain(chars.flat_map(char::to_lowercase))
                .collect()
        })
    }
}

impl AlertKind {
    /// Like [`AlertKind::title`], but the metadata of the document can set another title
    /// with `note-caption` and the like, which is how it's done in AsciiDoc.
    pub fn title_in(&self, metadata: Option<&Metadata>) -> String {
        let key = format!("{}-caption", self.name().to_ascii_lowercase());
        metadata
            .and_then(|metadata| metadata.get(&key)?.as_str())
            .map(str::trim)
            .filter(|caption| !caption.is_empty())
            .map_or_else(|| self.title(), str::to_string)
    }
}

impl fmt::Display for AlertKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.title())
    }
}

#[derive(Debug, Clone, PartialEq)]
/// A node in the document tree representing text, lists, headings, quotes, or alerts.
///
/// Paragraphs can contain nested paragraphs (for quotes, alerts, or nested lists), inline
/// [`Span`](crate::Span) content, or list entries depending on their
/// [`ParagraphType`]. Modeling paragraphs as an enum ensures only valid
/// combinations of data are representable (e.g. lists always carry entries).
///
/// # Examples
///
/// ```
/// use tdoc::{Paragraph, ParagraphType, Span};
///
/// // Simple paragraph with inline content.
/// let text = Paragraph::new_text().with_content(vec![Span::new_text("Hello!")]);
/// assert!(text.is_leaf());
///
/// // List paragraphs manage their items via entries.
/// let mut list = Paragraph::new_unordered_list();
/// list.add_list_item(vec![Paragraph::new_text().with_content(vec![Span::new_text("One")])]);
/// list.add_list_item(vec![Paragraph::new_text().with_content(vec![Span::new_text("Two")])]);
/// assert!(!list.is_leaf());
/// ```
pub enum Paragraph {
    /// A plain text paragraph with inline spans.
    Text { content: Vec<Span> },
    /// A level-1 heading paragraph.
    Header1 { content: Vec<Span> },
    /// A level-2 heading paragraph.
    Header2 { content: Vec<Span> },
    /// A level-3 heading paragraph.
    Header3 { content: Vec<Span> },
    /// A level-4 heading paragraph.
    Header4 { content: Vec<Span> },
    /// A level-5 heading paragraph.
    Header5 { content: Vec<Span> },
    /// A level-6 heading paragraph.
    Header6 { content: Vec<Span> },
    /// A preformatted code block paragraph.
    CodeBlock {
        /// What is written behind the opening fence in Markdown. This is usually the
        /// name of the language, but can have more to it, such as `rust,ignore`.
        language: Option<String>,
        content: Vec<Span>,
    },
    /// An ordered list paragraph that owns list entries.
    OrderedList { entries: Vec<Vec<Paragraph>> },
    /// An unordered/bulleted list paragraph.
    UnorderedList { entries: Vec<Vec<Paragraph>> },
    /// A checklist paragraph with checklist items.
    Checklist { items: Vec<ChecklistItem> },
    /// A block quote paragraph that contains nested paragraphs.
    Quote { children: Vec<Paragraph> },
    /// An alert: a note, a warning, and so on. It contains nested paragraphs.
    Alert {
        kind: AlertKind,
        children: Vec<Paragraph>,
    },
    /// A table paragraph composed of rows of cells.
    Table { rows: Vec<TableRow> },
    /// A horizontal rule / thematic break. Carries no content.
    HorizontalRule,
    /// A definition list pairing one or more terms with their descriptions.
    DefinitionList { items: Vec<DefinitionItem> },
    /// A footnote. It is shown elsewhere than where it is in the document, and spans
    /// with [`InlineStyle::Footnote`] refer to it. Case doesn't matter in labels.
    Footnote {
        label: String,
        children: Vec<Paragraph>,
    },
}

impl Paragraph {
    /// Creates a paragraph with the provided [`ParagraphType`]. An alert is a note, and
    /// the label of a footnote is `1`.
    pub fn new(paragraph_type: ParagraphType) -> Self {
        match paragraph_type {
            ParagraphType::Text => Self::new_text(),
            ParagraphType::Header1 => Self::new_header1(),
            ParagraphType::Header2 => Self::new_header2(),
            ParagraphType::Header3 => Self::new_header3(),
            ParagraphType::Header4 => Self::new_header4(),
            ParagraphType::Header5 => Self::new_header5(),
            ParagraphType::Header6 => Self::new_header6(),
            ParagraphType::CodeBlock => Self::new_code_block(),
            ParagraphType::OrderedList => Self::new_ordered_list(),
            ParagraphType::UnorderedList => Self::new_unordered_list(),
            ParagraphType::Checklist => Self::new_checklist(),
            ParagraphType::Quote => Self::new_quote(),
            ParagraphType::Alert => Self::new_alert(AlertKind::Note),
            ParagraphType::Table => Self::new_table(),
            ParagraphType::HorizontalRule => Self::new_horizontal_rule(),
            ParagraphType::DefinitionList => Self::new_definition_list(),
            ParagraphType::Footnote => Self::new_footnote("1"),
        }
    }

    /// Convenience constructor for [`ParagraphType::Text`].
    pub fn new_text() -> Self {
        Self::Text {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header1`].
    pub fn new_header1() -> Self {
        Self::Header1 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header2`].
    pub fn new_header2() -> Self {
        Self::Header2 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header3`].
    pub fn new_header3() -> Self {
        Self::Header3 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header4`].
    pub fn new_header4() -> Self {
        Self::Header4 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header5`].
    pub fn new_header5() -> Self {
        Self::Header5 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Header6`].
    pub fn new_header6() -> Self {
        Self::Header6 {
            content: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::CodeBlock`].
    pub fn new_code_block() -> Self {
        Self::CodeBlock {
            language: None,
            content: Vec::new(),
        }
    }

    /// Creates a heading. `level` is limited to what there is, from 1 to 6.
    pub fn new_header(level: u8) -> Self {
        match level {
            0 | 1 => Self::new_header1(),
            2 => Self::new_header2(),
            3 => Self::new_header3(),
            4 => Self::new_header4(),
            5 => Self::new_header5(),
            _ => Self::new_header6(),
        }
    }

    /// Convenience constructor for [`ParagraphType::OrderedList`].
    pub fn new_ordered_list() -> Self {
        Self::OrderedList {
            entries: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::UnorderedList`].
    pub fn new_unordered_list() -> Self {
        Self::UnorderedList {
            entries: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Checklist`].
    pub fn new_checklist() -> Self {
        Self::Checklist { items: Vec::new() }
    }

    /// Convenience constructor for [`ParagraphType::Quote`].
    pub fn new_quote() -> Self {
        Self::Quote {
            children: Vec::new(),
        }
    }

    /// Convenience constructor for [`ParagraphType::Alert`].
    ///
    /// ```
    /// use tdoc::{AlertKind, Paragraph, ParagraphType};
    ///
    /// let alert = Paragraph::new_alert(AlertKind::Warning);
    /// assert_eq!(alert.paragraph_type(), ParagraphType::Alert);
    /// assert_eq!(alert.alert(), Some(&AlertKind::Warning));
    /// ```
    pub fn new_alert(kind: AlertKind) -> Self {
        Self::Alert {
            kind,
            children: Vec::new(),
        }
    }

    /// An alert if there is a kind, or else a quote. Many formats write them alike.
    pub(crate) fn quote_or_alert(kind: Option<AlertKind>, children: Vec<Paragraph>) -> Self {
        match kind {
            Some(kind) => Self::Alert { kind, children },
            None => Self::Quote { children },
        }
    }

    /// Convenience constructor for [`ParagraphType::Table`].
    pub fn new_table() -> Self {
        Self::Table { rows: Vec::new() }
    }

    /// Convenience constructor for [`ParagraphType::HorizontalRule`].
    pub fn new_horizontal_rule() -> Self {
        Self::HorizontalRule
    }

    /// Convenience constructor for [`ParagraphType::DefinitionList`].
    pub fn new_definition_list() -> Self {
        Self::DefinitionList { items: Vec::new() }
    }

    /// Convenience constructor for [`ParagraphType::Footnote`].
    ///
    /// ```
    /// use tdoc::{Paragraph, Span};
    ///
    /// let text = Paragraph::new_text().with_content(vec![Span::new_text("See below")]);
    /// let footnote = Paragraph::new_footnote("1").with_children(vec![text]);
    /// assert_eq!(footnote.footnote_label(), Some("1"));
    /// ```
    pub fn new_footnote(label: impl Into<String>) -> Self {
        Self::Footnote {
            label: label.into(),
            children: Vec::new(),
        }
    }

    /// Returns the [`ParagraphType`] of the current paragraph.
    pub fn paragraph_type(&self) -> ParagraphType {
        match self {
            Paragraph::Text { .. } => ParagraphType::Text,
            Paragraph::Header1 { .. } => ParagraphType::Header1,
            Paragraph::Header2 { .. } => ParagraphType::Header2,
            Paragraph::Header3 { .. } => ParagraphType::Header3,
            Paragraph::Header4 { .. } => ParagraphType::Header4,
            Paragraph::Header5 { .. } => ParagraphType::Header5,
            Paragraph::Header6 { .. } => ParagraphType::Header6,
            Paragraph::CodeBlock { .. } => ParagraphType::CodeBlock,
            Paragraph::OrderedList { .. } => ParagraphType::OrderedList,
            Paragraph::UnorderedList { .. } => ParagraphType::UnorderedList,
            Paragraph::Checklist { .. } => ParagraphType::Checklist,
            Paragraph::Quote { .. } => ParagraphType::Quote,
            Paragraph::Alert { .. } => ParagraphType::Alert,
            Paragraph::Table { .. } => ParagraphType::Table,
            Paragraph::HorizontalRule => ParagraphType::HorizontalRule,
            Paragraph::DefinitionList { .. } => ParagraphType::DefinitionList,
            Paragraph::Footnote { .. } => ParagraphType::Footnote,
        }
    }

    /// Returns `true` if this paragraph cannot contain nested paragraphs.
    pub fn is_leaf(&self) -> bool {
        self.paragraph_type().is_leaf()
    }

    /// Whether this stands for an HTML element that must not be edited (see
    /// [`html::parse_with_locked_blocks`](crate::html::parse_with_locked_blocks)): a text
    /// with nothing but a single span, which has the element as its source. What the span
    /// contains is merely the text of the element.
    pub fn is_locked(&self) -> bool {
        let Paragraph::Text { content } = self else {
            return false;
        };
        matches!(
            content.as_slice(),
            [span] if span.style == InlineStyle::None
                && !span.children.is_empty()
                && span.raw_source(SourceFormat::Html).is_some()
        )
    }

    /// Returns the inline content for leaf paragraphs, or an empty slice otherwise.
    pub fn content(&self) -> &[Span] {
        match self {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content }
            | Paragraph::CodeBlock { content, .. } => content,
            _ => &[],
        }
    }

    /// Returns mutable inline content for leaf paragraphs.
    pub fn content_mut(&mut self) -> &mut Vec<Span> {
        match self {
            Paragraph::Text { content }
            | Paragraph::Header1 { content }
            | Paragraph::Header2 { content }
            | Paragraph::Header3 { content }
            | Paragraph::Header4 { content }
            | Paragraph::Header5 { content }
            | Paragraph::Header6 { content }
            | Paragraph::CodeBlock { content, .. } => content,
            _ => panic!("only leaf paragraphs contain inline content"),
        }
    }

    /// Replaces the inline content of the paragraph.
    pub fn with_content(self, content: Vec<Span>) -> Self {
        match self {
            Paragraph::Text { .. } => Paragraph::Text { content },
            Paragraph::Header1 { .. } => Paragraph::Header1 { content },
            Paragraph::Header2 { .. } => Paragraph::Header2 { content },
            Paragraph::Header3 { .. } => Paragraph::Header3 { content },
            Paragraph::Header4 { .. } => Paragraph::Header4 { content },
            Paragraph::Header5 { .. } => Paragraph::Header5 { content },
            Paragraph::Header6 { .. } => Paragraph::Header6 { content },
            Paragraph::CodeBlock { language, .. } => Paragraph::CodeBlock { language, content },
            _ => panic!("only leaf paragraphs can hold inline content"),
        }
    }

    /// Returns the level of a heading, from 1 to 6.
    pub fn heading_level(&self) -> Option<u8> {
        self.paragraph_type().heading_level()
    }

    /// Returns the language of a code block, if it has one.
    pub fn language(&self) -> Option<&str> {
        match self {
            Paragraph::CodeBlock { language, .. } => language.as_deref(),
            _ => None,
        }
    }

    /// Sets the language of a code block. Whitespace around it is removed, and an
    /// empty one is the same as none.
    pub fn with_language(self, language: Option<&str>) -> Self {
        match self {
            Paragraph::CodeBlock { content, .. } => Paragraph::CodeBlock {
                language: language
                    .map(str::trim)
                    .filter(|language| !language.is_empty())
                    .map(str::to_string),
                content,
            },
            _ => panic!("only code blocks have a language"),
        }
    }

    /// Returns the kind of an alert, or `None` for everything else.
    pub fn alert(&self) -> Option<&AlertKind> {
        match self {
            Paragraph::Alert { kind, .. } => Some(kind),
            _ => None,
        }
    }

    /// Returns the label of a footnote, or `None` for everything else.
    pub fn footnote_label(&self) -> Option<&str> {
        match self {
            Paragraph::Footnote { label, .. } => Some(label),
            _ => None,
        }
    }

    /// The child paragraphs of a quote or alert. Those of an alert have its title in
    /// front of them, for formats that have no other way to show what it is.
    /// See [`AlertKind::title_in`] for what the metadata is needed for.
    pub fn children_with_alert_title(&self, metadata: Option<&Metadata>) -> Cow<'_, [Paragraph]> {
        let children = self.children();
        let Some(alert) = self.alert() else {
            return Cow::Borrowed(children);
        };
        let title = Span::new_styled(InlineStyle::Bold)
            .with_children(vec![Span::new_text(alert.title_in(metadata))]);
        let mut output = vec![Paragraph::new_text().with_content(vec![title])];
        output.extend_from_slice(children);
        Cow::Owned(output)
    }

    /// Returns the child paragraphs of quotes, alerts and footnotes (or an empty slice).
    pub fn children(&self) -> &[Paragraph] {
        match self {
            Paragraph::Quote { children }
            | Paragraph::Alert { children, .. }
            | Paragraph::Footnote { children, .. } => children,
            _ => &[],
        }
    }

    /// Returns mutable child paragraphs of quotes, alerts and footnotes.
    pub fn children_mut(&mut self) -> &mut Vec<Paragraph> {
        match self {
            Paragraph::Quote { children }
            | Paragraph::Alert { children, .. }
            | Paragraph::Footnote { children, .. } => children,
            _ => panic!("only quotes, alerts and footnotes hold child paragraphs"),
        }
    }

    /// Replaces the paragraph's child paragraphs.
    pub fn with_children(self, children: Vec<Paragraph>) -> Self {
        match self {
            Paragraph::Quote { .. } => Paragraph::Quote { children },
            Paragraph::Alert { kind, .. } => Paragraph::Alert { kind, children },
            Paragraph::Footnote { label, .. } => Paragraph::Footnote { label, children },
            _ => panic!("only quotes, alerts and footnotes can hold child paragraphs"),
        }
    }

    /// Appends a child paragraph (used for quotes, alerts and footnotes).
    pub fn add_child(&mut self, child: Paragraph) {
        self.children_mut().push(child);
    }

    /// Returns the list entries for list paragraphs (or an empty slice).
    pub fn entries(&self) -> &[Vec<Paragraph>] {
        match self {
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries,
            _ => &[],
        }
    }

    /// Returns mutable access to list entries for list paragraphs.
    pub fn entries_mut(&mut self) -> &mut Vec<Vec<Paragraph>> {
        match self {
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => entries,
            _ => panic!("only list paragraphs can hold entries"),
        }
    }

    /// Replaces the paragraph's list entries.
    pub fn with_entries(self, entries: Vec<Vec<Paragraph>>) -> Self {
        match self {
            Paragraph::OrderedList { .. } => Paragraph::OrderedList { entries },
            Paragraph::UnorderedList { .. } => Paragraph::UnorderedList { entries },
            _ => panic!("only list paragraphs can hold entries"),
        }
    }

    /// Appends a single list item built from nested paragraphs.
    pub fn add_list_item(&mut self, item: Vec<Paragraph>) {
        self.entries_mut().push(item);
    }

    /// Returns the checklist items for checklist paragraphs (or an empty slice).
    pub fn checklist_items(&self) -> &[ChecklistItem] {
        match self {
            Paragraph::Checklist { items } => items,
            _ => &[],
        }
    }

    /// Returns mutable access to checklist items for checklist paragraphs.
    pub fn checklist_items_mut(&mut self) -> &mut Vec<ChecklistItem> {
        match self {
            Paragraph::Checklist { items } => items,
            _ => panic!("only checklist paragraphs can hold checklist items"),
        }
    }

    /// Replaces the paragraph's checklist items.
    pub fn with_checklist_items(self, items: Vec<ChecklistItem>) -> Self {
        match self {
            Paragraph::Checklist { .. } => Paragraph::Checklist { items },
            _ => panic!("only checklist paragraphs can hold checklist items"),
        }
    }

    /// Appends a single checklist item. Only valid for checklist paragraphs.
    pub fn add_checklist_item(&mut self, item: ChecklistItem) {
        self.checklist_items_mut().push(item);
    }

    /// Returns the table rows for table paragraphs (or an empty slice).
    pub fn rows(&self) -> &[TableRow] {
        match self {
            Paragraph::Table { rows } => rows,
            _ => &[],
        }
    }

    /// Returns mutable access to table rows for table paragraphs.
    pub fn rows_mut(&mut self) -> &mut Vec<TableRow> {
        match self {
            Paragraph::Table { rows } => rows,
            _ => panic!("only table paragraphs can hold rows"),
        }
    }

    /// Replaces the paragraph's table rows.
    pub fn with_rows(self, rows: Vec<TableRow>) -> Self {
        match self {
            Paragraph::Table { .. } => Paragraph::Table { rows },
            _ => panic!("only table paragraphs can hold rows"),
        }
    }

    /// Appends a single row to a table paragraph.
    pub fn add_row(&mut self, row: TableRow) {
        self.rows_mut().push(row);
    }

    /// Returns the items of a definition-list paragraph (or an empty slice).
    pub fn definition_items(&self) -> &[DefinitionItem] {
        match self {
            Paragraph::DefinitionList { items } => items,
            _ => &[],
        }
    }

    /// Returns mutable access to the items of a definition-list paragraph.
    pub fn definition_items_mut(&mut self) -> &mut Vec<DefinitionItem> {
        match self {
            Paragraph::DefinitionList { items } => items,
            _ => panic!("only definition-list paragraphs can hold definition items"),
        }
    }

    /// Replaces the paragraph's definition-list items.
    pub fn with_definition_items(self, items: Vec<DefinitionItem>) -> Self {
        match self {
            Paragraph::DefinitionList { .. } => Paragraph::DefinitionList { items },
            _ => panic!("only definition-list paragraphs can hold definition items"),
        }
    }

    /// Appends a single item to a definition-list paragraph.
    pub fn add_definition_item(&mut self, item: DefinitionItem) {
        self.definition_items_mut().push(item);
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
/// A single row inside a [`Paragraph::Table`].
///
/// Rows carry an ordered list of [`TableCell`]s. The same row may mix header
/// and data cells freely; that distinction lives on the individual cell.
pub struct TableRow {
    pub cells: Vec<TableCell>,
}

impl TableRow {
    /// Creates an empty table row.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the row's cells.
    pub fn with_cells(mut self, cells: Vec<TableCell>) -> Self {
        self.cells = cells;
        self
    }

    /// Appends a single cell to the row.
    pub fn add_cell(&mut self, cell: TableCell) {
        self.cells.push(cell);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The horizontal alignment of a [`TableCell`].
pub enum Alignment {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
/// A single cell inside a [`TableRow`].
///
/// Cells hold inline [`Span`](crate::Span) content and a flag distinguishing
/// header cells (`<th>`) from data cells (`<td>`).
pub struct TableCell {
    pub is_header: bool,
    /// How the content is aligned, if that is specified. In Markdown, all cells
    /// of a column have the same alignment. Other formats don't support it yet.
    pub alignment: Option<Alignment>,
    pub content: Vec<Span>,
}

impl TableCell {
    /// Creates a new cell with the given header flag.
    pub fn new(is_header: bool) -> Self {
        Self {
            is_header,
            alignment: None,
            content: Vec::new(),
        }
    }

    /// Creates a data cell (`<td>`) with empty content.
    pub fn new_data() -> Self {
        Self::new(false)
    }

    /// Creates a header cell (`<th>`) with empty content.
    pub fn new_header() -> Self {
        Self::new(true)
    }

    /// Sets the alignment of the cell.
    pub fn with_alignment(mut self, alignment: Option<Alignment>) -> Self {
        self.alignment = alignment;
        self
    }

    /// Replaces the inline content of the cell.
    pub fn with_content(mut self, content: Vec<Span>) -> Self {
        self.content = content;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
/// Represents a single item within a checklist.
///
/// Checklist items contain inline [`Span`](crate::Span) content along with
/// optional nested checklist items. Nested content is restricted to other
/// checklist items.
pub struct ChecklistItem {
    pub checked: bool,
    pub content: Vec<Span>,
    pub children: Vec<ChecklistItem>,
}

impl ChecklistItem {
    /// Creates a new checklist item with the provided completion state.
    pub fn new(checked: bool) -> Self {
        Self {
            checked,
            content: Vec::new(),
            children: Vec::new(),
        }
    }

    /// Replaces the inline content of the checklist item.
    pub fn with_content(mut self, content: Vec<Span>) -> Self {
        self.content = content;
        self
    }

    /// Replaces the nested checklist children.
    pub fn with_children(mut self, children: Vec<ChecklistItem>) -> Self {
        self.children = children;
        self
    }

    /// Appends a nested checklist item.
    pub fn add_child(&mut self, child: ChecklistItem) {
        self.children.push(child);
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
/// A single group within a [`Paragraph::DefinitionList`].
///
/// Each item pairs one or more terms (`<dt>`, inline content) with a single
/// definition (`<dd>`) made of block [`Paragraph`]s. When a source document
/// lists several definitions for the same term(s), they are folded into this
/// one definition as separate paragraphs — HTML `<dd>`s and Markdown `:` lines
/// alike. Grouping several terms together mirrors how definition lists are
/// authored in both HTML and Markdown, where consecutive terms share the
/// definition that follows them.
pub struct DefinitionItem {
    /// The terms being defined. Each term holds inline [`Span`] content.
    pub terms: Vec<Vec<Span>>,
    /// The definition for the terms, as a list of block [`Paragraph`]s. Multiple
    /// source definitions are represented as consecutive paragraphs here.
    pub definition: Vec<Paragraph>,
}

impl DefinitionItem {
    /// Creates an empty definition item with no terms or definition.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the item's terms.
    pub fn with_terms(mut self, terms: Vec<Vec<Span>>) -> Self {
        self.terms = terms;
        self
    }

    /// Replaces the item's definition (its block paragraphs).
    pub fn with_definition(mut self, definition: Vec<Paragraph>) -> Self {
        self.definition = definition;
        self
    }

    /// Appends a single term (inline content).
    pub fn add_term(&mut self, term: Vec<Span>) {
        self.terms.push(term);
    }

    /// Appends a single paragraph to the item's definition.
    pub fn add_definition_paragraph(&mut self, paragraph: Paragraph) {
        self.definition.push(paragraph);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paragraph_type_display() {
        assert_eq!(format!("{}", ParagraphType::Text), "Text");
        assert_eq!(format!("{}", ParagraphType::Header1), "Header Lvl 1");
    }

    #[test]
    fn test_html_tag_conversion() {
        assert_eq!(ParagraphType::Text.html_tag(), "p");
        assert_eq!(ParagraphType::from_html_tag("p"), Some(ParagraphType::Text));
        assert_eq!(ParagraphType::CodeBlock.html_tag(), "pre");
        assert_eq!(
            ParagraphType::from_html_tag("pre"),
            Some(ParagraphType::CodeBlock)
        );
        assert_eq!(ParagraphType::from_html_tag("div"), None);
    }

    #[test]
    fn test_is_leaf() {
        assert!(ParagraphType::Text.is_leaf());
        assert!(ParagraphType::Header1.is_leaf());
        assert!(ParagraphType::CodeBlock.is_leaf());
        assert!(!ParagraphType::OrderedList.is_leaf());
        assert!(!ParagraphType::Quote.is_leaf());
        assert!(!ParagraphType::Alert.is_leaf());
        assert!(!ParagraphType::Footnote.is_leaf());
    }

    #[test]
    fn test_paragraph_creation() {
        let p = Paragraph::new_text().with_content(vec![Span::new_text("Hello")]);

        assert_eq!(p.paragraph_type(), ParagraphType::Text);
        assert_eq!(p.content().len(), 1);
        assert_eq!(p.content()[0].text, "Hello");
    }
}
