//! Safe offline HTML rendering and response assembly for translated Markdown blocks.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use html_escape::{encode_double_quoted_attribute, encode_text};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Parser, Tag, TagEnd};
use rstrans_protocol::config::MarkdownViewMode;
use rstrans_protocol::types::{MarkdownBlockPatch, MarkdownRenderResponse};

use crate::diff::diff_blocks;
use crate::parser::{
    BlockKind, MathKind, ParsedBlock, TextPiece, is_safe_url, is_translatable_text,
    markdown_options, mask_math_spans, split_math_sentinels,
};

/// Single translatable prose segment extracted for daemon batch translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationItem {
    /// Hash of the owning [`ParsedBlock`].
    pub block_hash: String,
    /// Zero-based index into the owning block's `translatable_segments`.
    pub segment_index: usize,
    /// Source prose text to translate.
    pub text: String,
}

enum TextSource<'a> {
    Original,
    Translated {
        segments: &'a [String],
        cursor: usize,
    },
}

impl TextSource<'_> {
    fn next_text(&mut self, original: &str) -> String {
        match self {
            Self::Original => original.to_owned(),
            Self::Translated { segments, cursor } => {
                let idx = *cursor;
                *cursor = cursor.saturating_add(1);
                segments
                    .get(idx)
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| original.to_owned())
            }
        }
    }
}

enum LinkState {
    Safe,
    Blocked,
}

enum TableState {
    None,
    Head {
        alignments: Vec<Alignment>,
        col_index: usize,
    },
    Body {
        alignments: Vec<Alignment>,
        col_index: usize,
    },
}

struct ImageState {
    src: String,
    title: String,
    alt: String,
}

struct NestedCodeState {
    lang: Option<String>,
    body: String,
}

struct FragmentRenderer<'a> {
    masked: &'a crate::parser::MaskedMarkdown,
    source: TextSource<'a>,
    out: String,
    link_stack: Vec<LinkState>,
    table_state: TableState,
    image_state: Option<ImageState>,
    nested_code: Option<NestedCodeState>,
}

/// Collect translatable segment items for all changed blocks (deduplicated by block hash).
pub fn collect_translatable_items(
    blocks: &[ParsedBlock],
    known_hashes: &[String],
) -> Vec<TranslationItem> {
    let diff = diff_blocks(blocks, known_hashes);
    let mut seen = HashSet::new();
    let mut items = Vec::new();

    for block in diff.changed {
        if !seen.insert(block.hash.as_str()) {
            continue;
        }
        for (segment_index, text) in block.translatable_segments.iter().enumerate() {
            items.push(TranslationItem {
                block_hash: block.hash.clone(),
                segment_index,
                text: text.clone(),
            });
        }
    }

    items
}

/// Build a [`MarkdownRenderResponse`] from parsed blocks, cached hashes, and translated segments.
///
/// Returns `(response, unchanged_count, changed_count)`. The caller (`rstrans-daemon`) should
/// populate `response.cache_hits` and `response.network_translated` from engine metrics.
pub fn build_render_response<S: std::hash::BuildHasher>(
    blocks: &[ParsedBlock],
    known_hashes: &[String],
    translated_map: &HashMap<String, Vec<String>, S>,
    view_mode: MarkdownViewMode,
) -> (MarkdownRenderResponse, usize, usize) {
    let known: HashSet<&str> = known_hashes.iter().map(String::as_str).collect();
    let mut block_order = Vec::with_capacity(blocks.len());
    let mut patches = Vec::with_capacity(blocks.len());
    let mut unchanged_count: usize = 0;
    let mut changed_count: usize = 0;

    for block in blocks {
        block_order.push(block.hash.clone());
        if known.contains(block.hash.as_str()) {
            unchanged_count = unchanged_count.saturating_add(1);
            patches.push(MarkdownBlockPatch {
                hash: block.hash.clone(),
                start_line: block.start_line,
                end_line: block.end_line,
                html: String::new(),
                unchanged: true,
            });
        } else {
            changed_count = changed_count.saturating_add(1);
            let translated = translated_map
                .get(&block.hash)
                .map_or(&[][..], Vec::as_slice);
            patches.push(MarkdownBlockPatch {
                hash: block.hash.clone(),
                start_line: block.start_line,
                end_line: block.end_line,
                html: render_block_html(block, translated, view_mode),
                unchanged: false,
            });
        }
    }

    let response = MarkdownRenderResponse {
        block_order,
        patches,
        view_mode,
        cache_hits: 0,
        network_translated: 0,
    };

    (response, unchanged_count, changed_count)
}

/// Render a single [`ParsedBlock`] to safe HTML with source-line and hash attributes.
pub fn render_block_html(
    block: &ParsedBlock,
    translated_segments: &[String],
    view_mode: MarkdownViewMode,
) -> String {
    let mut out = String::new();
    let escaped_hash = encode_double_quoted_attribute(&block.hash);
    let _ = write!(
        out,
        "<div class=\"rst-block rst-block-{}\" data-source-line=\"{}\" data-end-line=\"{}\" data-block-hash=\"{}\">",
        block.kind.css_class(),
        block.start_line,
        block.end_line,
        escaped_hash,
    );

    match &block.kind {
        BlockKind::CodeBlock { .. }
        | BlockKind::MathBlock
        | BlockKind::ThematicBreak
        | BlockKind::RawHtml => {
            render_protected_block(&mut out, block);
        }
        _ => {
            if block.translatable_segments.is_empty() {
                out.push_str(&render_markdown_fragment(
                    &block.raw_markdown,
                    TextSource::Original,
                ));
            } else {
                match view_mode {
                    MarkdownViewMode::Bilingual => {
                        out.push_str("<div class=\"rst-orig\">");
                        out.push_str(&render_markdown_fragment(
                            &block.raw_markdown,
                            TextSource::Original,
                        ));
                        out.push_str("</div><div class=\"rst-tr\">");
                        out.push_str(&render_markdown_fragment(
                            &block.raw_markdown,
                            TextSource::Translated {
                                segments: translated_segments,
                                cursor: 0,
                            },
                        ));
                        out.push_str("</div>");
                    }
                    MarkdownViewMode::Replace => {
                        out.push_str(&render_markdown_fragment(
                            &block.raw_markdown,
                            TextSource::Translated {
                                segments: translated_segments,
                                cursor: 0,
                            },
                        ));
                    }
                }
            }
        }
    }

    out.push_str("</div>");
    out
}

fn render_protected_block(out: &mut String, block: &ParsedBlock) {
    match &block.kind {
        BlockKind::CodeBlock { lang } => {
            let parser = Parser::new_ext(&block.raw_markdown, markdown_options());
            let mut code_body = String::new();
            let mut in_code = false;
            for event in parser {
                match event {
                    Event::Start(Tag::CodeBlock(_)) => in_code = true,
                    Event::End(TagEnd::CodeBlock) => in_code = false,
                    Event::Text(text) if in_code => code_body.push_str(&text),
                    _ => {}
                }
            }
            push_code_block(out, lang.as_deref(), &code_body);
        }
        BlockKind::MathBlock => {
            out.push_str("<div class=\"math-block\">");
            out.push_str(&encode_text(block.raw_markdown.trim()));
            out.push_str("</div>");
        }
        BlockKind::ThematicBreak => {
            out.push_str("<hr />");
        }
        BlockKind::RawHtml => {
            out.push_str("<div class=\"rst-raw-html\">");
            out.push_str(&encode_text(&block.raw_markdown));
            out.push_str("</div>");
        }
        _ => {}
    }
}

fn push_code_block(out: &mut String, lang: Option<&str>, code_body: &str) {
    out.push_str("<pre><code");
    if let Some(name) = lang.filter(|s| !s.is_empty()) {
        let _ = write!(
            out,
            " class=\"language-{}\"",
            encode_double_quoted_attribute(name)
        );
    }
    out.push('>');
    out.push_str(&encode_text(code_body));
    out.push_str("</code></pre>");
}

fn heading_tag(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "h1",
        HeadingLevel::H2 => "h2",
        HeadingLevel::H3 => "h3",
        HeadingLevel::H4 => "h4",
        HeadingLevel::H5 => "h5",
        HeadingLevel::H6 => "h6",
    }
}

fn alignment_attr(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::None => "",
        Alignment::Left => " style=\"text-align:left;\"",
        Alignment::Center => " style=\"text-align:center;\"",
        Alignment::Right => " style=\"text-align:right;\"",
    }
}

fn render_markdown_fragment(raw_markdown: &str, source: TextSource<'_>) -> String {
    let masked = mask_math_spans(raw_markdown);
    let parser = Parser::new_ext(&masked.text, markdown_options());
    let mut renderer = FragmentRenderer {
        masked: &masked,
        source,
        out: String::new(),
        link_stack: Vec::new(),
        table_state: TableState::None,
        image_state: None,
        nested_code: None,
    };

    for event in parser {
        renderer.process_event(event);
    }

    renderer.out
}

impl FragmentRenderer<'_> {
    fn process_event(&mut self, event: Event<'_>) {
        if self.image_state.is_some() {
            self.process_image_event(event);
            return;
        }
        if self.nested_code.is_some() {
            self.process_code_event(event);
            return;
        }
        match event {
            Event::Start(tag) => self.handle_start_tag(&tag),
            Event::End(tag_end) => self.handle_end_tag(tag_end),
            Event::Text(text) => self.process_text_event(&text),
            Event::Code(code) => {
                self.out.push_str("<code>");
                self.out.push_str(&encode_text(&code));
                self.out.push_str("</code>");
            }
            Event::InlineMath(latex) => {
                self.out.push_str("<span class=\"math-inline\">$");
                self.out.push_str(&encode_text(&latex));
                self.out.push_str("$</span>");
            }
            Event::DisplayMath(latex) => {
                self.out.push_str("<div class=\"math-block\">$$");
                self.out.push_str(&encode_text(&latex));
                self.out.push_str("$$</div>");
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.out.push_str(&encode_text(&html));
            }
            Event::FootnoteReference(name) => {
                let _ = write!(
                    self.out,
                    "<sup class=\"footnote-ref\">[{}]</sup>",
                    encode_text(&name)
                );
            }
            Event::SoftBreak => self.out.push('\n'),
            Event::HardBreak => self.out.push_str("<br />"),
            Event::Rule => self.out.push_str("<hr />"),
            Event::TaskListMarker(checked) => {
                if checked {
                    self.out
                        .push_str("<input type=\"checkbox\" checked disabled /> ");
                } else {
                    self.out.push_str("<input type=\"checkbox\" disabled /> ");
                }
            }
        }
    }

    fn process_image_event(&mut self, event: Event<'_>) {
        let Some(image) = self.image_state.as_mut() else {
            return;
        };
        match event {
            Event::End(TagEnd::Image) => {
                if let Some(done) = self.image_state.take() {
                    push_image(&mut self.out, &done);
                }
            }
            Event::Text(text) => {
                for piece in split_math_sentinels(&text, self.masked) {
                    match piece {
                        TextPiece::Math(token) => image.alt.push_str(&token.raw),
                        TextPiece::Text(plain) => push_rendered_text(
                            &mut image.alt,
                            plain,
                            &mut self.source,
                            EscapeTarget::Plain,
                        ),
                    }
                }
            }
            Event::Code(code) => image.alt.push_str(&code),
            _ => {}
        }
    }

    fn process_code_event(&mut self, event: Event<'_>) {
        match event {
            Event::End(TagEnd::CodeBlock) => {
                if let Some(code) = self.nested_code.take() {
                    push_code_block(&mut self.out, code.lang.as_deref(), &code.body);
                }
            }
            Event::Text(text) => {
                if let Some(code) = self.nested_code.as_mut() {
                    code.body.push_str(&text);
                }
            }
            _ => {}
        }
    }

    fn process_text_event(&mut self, text: &str) {
        for piece in split_math_sentinels(text, self.masked) {
            match piece {
                TextPiece::Math(token) => push_math_token(&mut self.out, token.kind, &token.raw),
                TextPiece::Text(plain) => {
                    push_rendered_text(
                        &mut self.out,
                        plain,
                        &mut self.source,
                        EscapeTarget::HtmlText,
                    );
                }
            }
        }
    }

    fn handle_start_tag(&mut self, tag: &Tag<'_>) {
        match tag {
            Tag::Paragraph => self.out.push_str("<p>"),
            Tag::Heading { level, .. } => {
                let _ = write!(self.out, "<{}>", heading_tag(*level));
            }
            Tag::BlockQuote(_) => self.out.push_str("<blockquote>"),
            Tag::List(Some(start)) => self.open_ordered_list(*start),
            Tag::List(None) => self.out.push_str("<ul>"),
            Tag::Item => self.out.push_str("<li>"),
            Tag::Emphasis => self.out.push_str("<em>"),
            Tag::Strong => self.out.push_str("<strong>"),
            Tag::Strikethrough => self.out.push_str("<del>"),
            Tag::Link {
                dest_url, title, ..
            } => self.open_link(dest_url, title),
            Tag::Image {
                dest_url, title, ..
            } => {
                self.image_state = Some(ImageState {
                    src: dest_url.to_string(),
                    title: title.to_string(),
                    alt: String::new(),
                });
            }
            Tag::Table(alignments) => self.open_table(alignments),
            Tag::TableHead => self.open_table_head(),
            Tag::TableRow => self.open_table_row(),
            Tag::TableCell => self.open_table_cell(),
            Tag::CodeBlock(kind) => self.open_code_block(kind),
            Tag::FootnoteDefinition(name) => {
                let _ = write!(
                    self.out,
                    "<div class=\"footnote-def\" data-footnote=\"{}\">",
                    encode_double_quoted_attribute(name)
                );
            }
            Tag::HtmlBlock
            | Tag::MetadataBlock(_)
            | Tag::Superscript
            | Tag::Subscript
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => {}
        }
    }

    fn open_ordered_list(&mut self, start: u64) {
        if start == 1 {
            self.out.push_str("<ol>");
        } else {
            let _ = write!(self.out, "<ol start=\"{start}\">");
        }
    }

    fn open_link(&mut self, dest_url: &str, title: &str) {
        if is_safe_url(dest_url) {
            self.link_stack.push(LinkState::Safe);
            let _ = write!(
                self.out,
                "<a href=\"{}\" rel=\"noopener noreferrer\"",
                encode_double_quoted_attribute(dest_url),
            );
            if !title.is_empty() {
                let _ = write!(
                    self.out,
                    " title=\"{}\"",
                    encode_double_quoted_attribute(title)
                );
            }
            self.out.push('>');
        } else {
            self.link_stack.push(LinkState::Blocked);
            self.out.push_str("<span class=\"rst-blocked-link\">");
        }
    }

    fn open_table(&mut self, alignments: &[Alignment]) {
        self.table_state = TableState::Body {
            alignments: alignments.to_vec(),
            col_index: 0,
        };
        self.out.push_str("<table>");
    }

    fn open_table_head(&mut self) {
        if let TableState::Body { alignments, .. } | TableState::Head { alignments, .. } =
            &mut self.table_state
        {
            self.table_state = TableState::Head {
                alignments: std::mem::take(alignments),
                col_index: 0,
            };
        }
        self.out.push_str("<thead><tr>");
    }

    fn open_table_row(&mut self) {
        if let TableState::Body { col_index, .. } = &mut self.table_state {
            *col_index = 0;
        }
        self.out.push_str("<tr>");
    }

    fn open_table_cell(&mut self) {
        match &mut self.table_state {
            TableState::Head {
                alignments,
                col_index,
            } => {
                let align = alignments
                    .get(*col_index)
                    .copied()
                    .unwrap_or(Alignment::None);
                *col_index = col_index.saturating_add(1);
                let _ = write!(self.out, "<th{}>", alignment_attr(align));
            }
            TableState::Body {
                alignments,
                col_index,
            } => {
                let align = alignments
                    .get(*col_index)
                    .copied()
                    .unwrap_or(Alignment::None);
                *col_index = col_index.saturating_add(1);
                let _ = write!(self.out, "<td{}>", alignment_attr(align));
            }
            TableState::None => self.out.push_str("<td>"),
        }
    }

    fn open_code_block(&mut self, kind: &CodeBlockKind<'_>) {
        let lang = match kind {
            CodeBlockKind::Indented => None,
            CodeBlockKind::Fenced(info) => info
                .split_whitespace()
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };
        self.nested_code = Some(NestedCodeState {
            lang,
            body: String::new(),
        });
    }

    fn handle_end_tag(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => self.out.push_str("</p>"),
            TagEnd::Heading(level) => {
                let _ = write!(self.out, "</{}>", heading_tag(level));
            }
            TagEnd::BlockQuote(_) => self.out.push_str("</blockquote>"),
            TagEnd::List(ordered) => {
                if ordered {
                    self.out.push_str("</ol>");
                } else {
                    self.out.push_str("</ul>");
                }
            }
            TagEnd::Item => self.out.push_str("</li>"),
            TagEnd::Emphasis => self.out.push_str("</em>"),
            TagEnd::Strong => self.out.push_str("</strong>"),
            TagEnd::Strikethrough => self.out.push_str("</del>"),
            TagEnd::Link => match self.link_stack.pop() {
                Some(LinkState::Safe) => self.out.push_str("</a>"),
                Some(LinkState::Blocked) | None => self.out.push_str("</span>"),
            },
            TagEnd::Table => {
                if matches!(self.table_state, TableState::Body { .. }) {
                    self.out.push_str("</tbody>");
                }
                self.table_state = TableState::None;
                self.out.push_str("</table>");
            }
            TagEnd::TableHead => {
                self.out.push_str("</tr></thead><tbody>");
                if let TableState::Head { alignments, .. } = &mut self.table_state {
                    self.table_state = TableState::Body {
                        alignments: std::mem::take(alignments),
                        col_index: 0,
                    };
                }
            }
            TagEnd::TableRow => self.out.push_str("</tr>"),
            TagEnd::TableCell => match self.table_state {
                TableState::Head { .. } => self.out.push_str("</th>"),
                TableState::Body { .. } | TableState::None => self.out.push_str("</td>"),
            },
            TagEnd::FootnoteDefinition => self.out.push_str("</div>"),
            TagEnd::Image
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_)
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => {}
        }
    }
}

#[derive(Clone, Copy)]
enum EscapeTarget {
    HtmlText,
    Plain,
}

fn push_rendered_text(
    out: &mut String,
    plain: &str,
    source: &mut TextSource<'_>,
    escape: EscapeTarget,
) {
    let trimmed = plain.trim();
    let final_text = if is_translatable_text(trimmed) {
        let leading_len = plain.len().saturating_sub(plain.trim_start().len());
        let trailing_len = plain.len().saturating_sub(plain.trim_end().len());
        let leading = &plain[..leading_len];
        let trailing = &plain[plain.len().saturating_sub(trailing_len)..];
        let replaced = source.next_text(trimmed);
        let mut combined = String::with_capacity(
            leading
                .len()
                .saturating_add(replaced.len())
                .saturating_add(trailing.len()),
        );
        combined.push_str(leading);
        combined.push_str(&replaced);
        combined.push_str(trailing);
        combined
    } else {
        plain.to_owned()
    };

    match escape {
        EscapeTarget::HtmlText => out.push_str(&encode_text(&final_text)),
        EscapeTarget::Plain => out.push_str(&final_text),
    }
}

fn push_math_token(out: &mut String, kind: MathKind, raw: &str) {
    match kind {
        MathKind::Inline => {
            out.push_str("<span class=\"math-inline\">");
            out.push_str(&encode_text(raw));
            out.push_str("</span>");
        }
        MathKind::Display => {
            out.push_str("<div class=\"math-block\">");
            out.push_str(&encode_text(raw));
            out.push_str("</div>");
        }
    }
}

fn push_image(out: &mut String, image: &ImageState) {
    if is_safe_url(&image.src) {
        let _ = write!(
            out,
            "<img src=\"{}\" alt=\"{}\"",
            encode_double_quoted_attribute(&image.src),
            encode_double_quoted_attribute(&image.alt),
        );
        if !image.title.is_empty() {
            let _ = write!(
                out,
                " title=\"{}\"",
                encode_double_quoted_attribute(&image.title)
            );
        }
        out.push_str(" />");
    } else {
        out.push_str("<span class=\"rst-blocked-image\">");
        out.push_str(&encode_text(&image.alt));
        out.push_str("</span>");
    }
}
