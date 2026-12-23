//! tdoc is a toolkit for building, parsing, formatting, and exporting documents
//! across FTML, HTML, Markdown, AsciiDoc, and Gemini.
//!
//! The crate is centered around three core concepts:
//! - [`Document`], [`Paragraph`], and [`Span`], which form an in-memory tree
//!   representation of document content.
//! - Format modules (see [`ftml`], [`html`], [`markdown`], `asciidoc`, and [`gemini`]) that
//!   provide both parsers and writers for each external format.
//! - A [`formatter`] for rendering the tree to richly styled terminal output.
//!
//! Checklists (Markdown `- [ ]` entries or HTML `<input type="checkbox">`
//! lists) map to [`ParagraphType::Checklist`] nodes that store [`ChecklistItem`]
//! children. Nested checklist items are preserved end-to-end so complex task
//! hierarchies round-trip across every parser and writer.
//!
//! Definition lists (HTML `<dl>`, or the PHP Markdown Extra `Term` / `:
//! definition` syntax) map to [`ParagraphType::DefinitionList`] nodes holding
//! [`DefinitionItem`] children, each pairing one or more terms with a single
//! definition made of block paragraphs. Unlike checklists, they do not survive
//! every format: FTML and Gemtext have no such element, so those writers
//! flatten the structure into text, and Markdown cannot express several terms
//! sharing one definition. See the
//! [README](https://github.com/roblillack/tdoc#definition-lists) for what each
//! writer does.
//!
//! A footnote is a [`ParagraphType::Footnote`] node with a label, and spans with
//! [`InlineStyle::Footnote`] refer to it.
//!
//! Most applications start by building a [`Document`] manually or converting
//! some source text via one of the format modules, manipulate or inspect the
//! tree, and finally render it with [`ftml::Writer`], [`html::Writer`], or
//! [`formatter::Formatter`].
//!
//! # Features
//!
//! - `markdown` (default): the `markdown` module and YAML front matter
//!   (`metadata::extract`, `metadata::serialize`). Pulls in
//!   `pulldown-cmark` and `serde_yaml`.
//! - `asciidoc` (default): the `asciidoc` module. Pulls in `asciidoc-parser`.
//! - `cli` (default): the terminal pager, and what the `tdoc` program needs
//!   besides it (`clap`, `crossterm`, `atty`, `url`). The program needs this,
//!   `markdown` and `asciidoc`.
//! - `remote` (default): fetching documents over HTTP(S) and Gemini in the
//!   `tdoc` program.
//!
//! A library user that only builds, parses and writes documents can turn the
//! defaults off and pick `markdown` if it needs it:
//!
//! ```toml
//! tdoc = { version = "0.12", default-features = false, features = ["markdown"] }
//! ```

mod macros;

#[cfg(feature = "asciidoc")]
pub mod asciidoc;
pub mod document;
mod footnotes;
pub mod formatter;
pub mod ftml;
pub mod gemini;
pub mod html;
pub mod inline;
#[cfg(feature = "markdown")]
pub mod markdown;
pub mod metadata;
#[cfg(feature = "cli")]
pub mod pager;
pub mod paragraph;
#[cfg_attr(not(all(feature = "markdown", feature = "asciidoc")), allow(dead_code))]
pub mod source;
pub mod test_helpers;

pub use document::Document;
pub use inline::{InlineStyle, RawSource, SourceFormat, Span};
#[cfg(feature = "cli")]
pub use pager::*;
pub use paragraph::{
    AlertKind, Alignment, ChecklistItem, DefinitionItem, Paragraph, ParagraphType, TableCell,
    TableRow,
};
pub use source::SourceDocument;

/// Convenience result type used across parsing and writing APIs.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
