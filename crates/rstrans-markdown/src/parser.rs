//! Markdown block parsing, line mapping, hashing, and inline protection.

use std::sync::LazyLock;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use regex::Regex;

/// Structural category of a top-level Markdown block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// ATX or Setext heading with level `1..=6`.
    Heading(u8),
    /// Standard prose paragraph.
    Paragraph,
    /// Top-level list item (ordered, unordered, or task list item).
    ListItem,
    /// Block quote container.
    BlockQuote,
    /// GitHub-Flavored Markdown table.
    Table,
    /// Fenced or indented code block with an optional language tag.
    CodeBlock {
        /// Optional fence language identifier.
        lang: Option<String>,
    },
    /// Display LaTeX math block (`$$...$$`).
    MathBlock,
    /// Thematic break (`---`, `***`, `___`).
    ThematicBreak,
    /// Top-level raw HTML block (escaped on render).
    RawHtml,
}

impl BlockKind {
    /// Returns a stable string identifier used in content hashes.
    pub fn hash_tag(&self) -> String {
        match self {
            Self::Heading(level) => format!("heading:{level}"),
            Self::Paragraph => "paragraph".to_owned(),
            Self::ListItem => "list_item".to_owned(),
            Self::BlockQuote => "blockquote".to_owned(),
            Self::Table => "table".to_owned(),
            Self::CodeBlock { lang } => match lang {
                Some(name) => format!("code:{name}"),
                None => "code".to_owned(),
            },
            Self::MathBlock => "math_block".to_owned(),
            Self::ThematicBreak => "thematic_break".to_owned(),
            Self::RawHtml => "raw_html".to_owned(),
        }
    }

    /// Returns a CSS modifier suffix for this block kind.
    pub(crate) fn css_class(&self) -> &'static str {
        match self {
            Self::Heading(_) => "heading",
            Self::Paragraph => "paragraph",
            Self::ListItem => "list-item",
            Self::BlockQuote => "blockquote",
            Self::Table => "table",
            Self::CodeBlock { .. } => "code",
            Self::MathBlock => "math",
            Self::ThematicBreak => "hr",
            Self::RawHtml => "raw-html",
        }
    }

    /// Returns whether this block kind is excluded from translation.
    pub fn is_protected(&self) -> bool {
        matches!(
            self,
            Self::CodeBlock { .. } | Self::MathBlock | Self::ThematicBreak | Self::RawHtml
        )
    }
}

/// Top-level parsed Markdown block with line mapping and translatable segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBlock {
    /// `blake3` hex digest computed from `kind` and `raw_markdown`.
    pub hash: String,
    /// Zero-based inclusive starting line number in the source document.
    pub start_line: u32,
    /// Zero-based inclusive ending line number in the source document.
    pub end_line: u32,
    /// Structural block category.
    pub kind: BlockKind,
    /// Exact source slice for this block.
    pub raw_markdown: String,
    /// Ordered prose segments eligible for translation (empty for protected blocks).
    pub translatable_segments: Vec<String>,
}

/// Kind of protected LaTeX math span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MathKind {
    /// Inline math (`$...$`).
    Inline,
    /// Display math (`$$...$$`).
    Display,
}

/// Captured verbatim math span replaced by a sentinel during AST parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MathToken {
    /// Whether this span is inline or display math.
    pub(crate) kind: MathKind,
    /// Verbatim LaTeX source including delimiters (`$...$` or `$$...$$`).
    pub(crate) raw: String,
}

/// Result of masking math spans outside code spans in a Markdown fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MaskedMarkdown {
    /// Markdown text with math spans replaced by collision-free sentinels.
    pub(crate) text: String,
    /// Collision-free sentinel prefix.
    pub(crate) prefix: String,
    /// Ordered table of captured math spans indexed by sentinel number.
    pub(crate) tokens: Vec<MathToken>,
}

/// Piece emitted when splitting text on math sentinels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextPiece<'a> {
    /// Plain prose slice.
    Text(&'a str),
    /// Protected math token.
    Math(&'a MathToken),
}

/// Return the standard GFM `pulldown-cmark` options used by `rstrans-markdown`.
pub(crate) fn markdown_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
}

static UNSAFE_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i)(?:javascript|vbscript|data):").expect("valid static regex")
});

/// Check whether a link or image URL uses a safe scheme.
pub(crate) fn is_safe_url(url: &str) -> bool {
    let normalized: String = url
        .chars()
        .filter(|ch| !ch.is_ascii_control() && !ch.is_ascii_whitespace())
        .collect();
    !UNSAFE_SCHEME_RE.is_match(&normalized)
}

/// Precomputed byte-offset-to-line index supporting LF and CRLF line endings.
struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0];
        for (idx, byte) in source.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(idx.saturating_add(1));
            }
        }
        Self { line_starts }
    }

    fn line_of_byte(&self, byte_offset: usize) -> u32 {
        let idx = match self.line_starts.binary_search(&byte_offset) {
            Ok(exact) => exact,
            Err(insert) => insert.saturating_sub(1),
        };
        u32::try_from(idx).unwrap_or(u32::MAX)
    }

    fn range_to_lines(&self, source: &str, start: usize, end: usize) -> (u32, u32) {
        let clamped_start = start.min(source.len());
        let mut clamped_end = end.min(source.len());
        let bytes = source.as_bytes();
        while clamped_end > clamped_start {
            let last = bytes[clamped_end.saturating_sub(1)];
            if last == b'\n' || last == b'\r' {
                clamped_end = clamped_end.saturating_sub(1);
            } else {
                break;
            }
        }
        let start_line = self.line_of_byte(clamped_start);
        let end_byte = if clamped_end > clamped_start {
            clamped_end.saturating_sub(1)
        } else {
            clamped_start
        };
        let end_line = self.line_of_byte(end_byte);
        (start_line, end_line.max(start_line))
    }
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn parse_code_lang(kind: &CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Indented => None,
        CodeBlockKind::Fenced(info) => info
            .split_whitespace()
            .next()
            .filter(|tok| !tok.is_empty())
            .map(str::to_owned),
    }
}

fn compute_block_hash(kind: &BlockKind, raw_markdown: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(kind.hash_tag().as_bytes());
    hasher.update(b"\0");
    hasher.update(raw_markdown.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn is_display_math_block(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 4 || !trimmed.starts_with("$$") || !trimmed.ends_with("$$") {
        return false;
    }
    let inner = &trimmed[2..trimmed.len().saturating_sub(2)];
    !inner.trim().is_empty() && !has_unescaped_double_dollar(inner)
}

fn has_unescaped_double_dollar(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut idx: usize = 0;
    while idx.saturating_add(1) < bytes.len() {
        if bytes[idx] == b'\\' {
            idx = idx.saturating_add(2);
            continue;
        }
        if bytes[idx] == b'$' && bytes[idx.saturating_add(1)] == b'$' {
            return true;
        }
        idx = idx.saturating_add(1);
    }
    false
}

fn choose_sentinel_prefix(raw: &str) -> String {
    let mut candidate = "\u{E000}RSTMATH".to_owned();
    while raw.contains(&candidate) {
        candidate.push('X');
    }
    candidate
}

fn count_run(bytes: &[u8], start: usize, needle: u8) -> usize {
    let mut end = start;
    while end < bytes.len() && bytes[end] == needle {
        end = end.saturating_add(1);
    }
    end.saturating_sub(start)
}

fn find_closing_backticks(bytes: &[u8], start: usize, run_len: usize) -> Option<usize> {
    let mut idx = start;
    while idx < bytes.len() {
        if bytes[idx] == b'`' {
            let count = count_run(bytes, idx, b'`');
            if count == run_len {
                return Some(idx.saturating_add(count));
            }
            idx = idx.saturating_add(count);
        } else {
            idx = idx.saturating_add(1);
        }
    }
    None
}

fn find_closing_double_dollar(bytes: &[u8], start: usize) -> Option<usize> {
    let mut idx = start;
    while idx.saturating_add(1) < bytes.len() {
        if bytes[idx] == b'\\' {
            idx = idx.saturating_add(2);
            continue;
        }
        if bytes[idx] == b'$' && bytes[idx.saturating_add(1)] == b'$' {
            return Some(idx.saturating_add(2));
        }
        idx = idx.saturating_add(1);
    }
    None
}

fn find_closing_single_dollar(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start].is_ascii_whitespace() {
        return None;
    }
    let mut idx = start;
    while idx < bytes.len() {
        if bytes[idx] == b'\n' || bytes[idx] == b'\r' {
            return None;
        }
        if bytes[idx] == b'\\' {
            idx = idx.saturating_add(2);
            continue;
        }
        if bytes[idx] == b'$' {
            let prev_ws = idx > start && bytes[idx.saturating_sub(1)].is_ascii_whitespace();
            let next_dollar =
                idx.saturating_add(1) < bytes.len() && bytes[idx.saturating_add(1)] == b'$';
            let next_digit = idx.saturating_add(1) < bytes.len()
                && bytes[idx.saturating_add(1)].is_ascii_digit();
            if idx > start && !prev_ws && !next_dollar && !next_digit {
                return Some(idx.saturating_add(1));
            }
            return None;
        }
        idx = idx.saturating_add(1);
    }
    None
}

fn find_closing_tilde_fence(raw: &str, start: usize, fence_len: usize) -> usize {
    let bytes = raw.as_bytes();
    let mut pos = start;
    // Skip opening fence info line.
    while pos < bytes.len() && bytes[pos] != b'\n' {
        pos = pos.saturating_add(1);
    }
    if pos < bytes.len() {
        pos = pos.saturating_add(1);
    }
    while pos < bytes.len() {
        let mut line_start = pos;
        let mut spaces = 0usize;
        while line_start < bytes.len() && bytes[line_start] == b' ' && spaces < 3 {
            line_start = line_start.saturating_add(1);
            spaces += 1;
        }
        let tilde_count = count_run(bytes, line_start, b'~');
        let mut line_end = pos;
        while line_end < bytes.len() && bytes[line_end] != b'\n' {
            line_end = line_end.saturating_add(1);
        }
        if tilde_count >= fence_len
            && bytes[line_start.saturating_add(tilde_count)..line_end]
                .iter()
                .all(|b| matches!(b, b' ' | b'\t' | b'\r'))
        {
            return if line_end < bytes.len() {
                line_end.saturating_add(1)
            } else {
                line_end
            };
        }
        pos = if line_end < bytes.len() {
            line_end.saturating_add(1)
        } else {
            break;
        };
    }
    bytes.len()
}

/// Mask `$$...$$` and `$...$` spans outside backtick code spans using collision-free sentinels.
pub(crate) fn mask_math_spans(raw: &str) -> MaskedMarkdown {
    let prefix = choose_sentinel_prefix(raw);
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut tokens = Vec::new();
    let mut idx = 0;

    while idx < bytes.len() {
        // Skip fenced `~~~` code blocks verbatim (start of line with up to 3 leading spaces).
        let is_line_start = idx == 0 || bytes[idx.saturating_sub(1)] == b'\n';
        if is_line_start {
            let mut probe = idx;
            let mut spaces = 0usize;
            while probe < bytes.len() && bytes[probe] == b' ' && spaces < 3 {
                probe = probe.saturating_add(1);
                spaces += 1;
            }
            let tilde_len = count_run(bytes, probe, b'~');
            if tilde_len >= 3 {
                let close_end = find_closing_tilde_fence(raw, probe, tilde_len);
                out.push_str(&raw[idx..close_end]);
                idx = close_end;
                continue;
            }
        }

        if bytes[idx] == b'\\' && idx.saturating_add(1) < bytes.len() {
            let ch_end = next_char_boundary(raw, idx.saturating_add(1));
            out.push_str(&raw[idx..ch_end]);
            idx = ch_end;
            continue;
        }

        if bytes[idx] == b'`' {
            let run_len = count_run(bytes, idx, b'`');
            if let Some(close_end) =
                find_closing_backticks(bytes, idx.saturating_add(run_len), run_len)
            {
                out.push_str(&raw[idx..close_end]);
                idx = close_end;
                continue;
            }
            out.push_str(&raw[idx..idx.saturating_add(run_len)]);
            idx = idx.saturating_add(run_len);
            continue;
        }

        if bytes[idx] == b'$' {
            if idx.saturating_add(1) < bytes.len() && bytes[idx.saturating_add(1)] == b'$' {
                if let Some(close_end) = find_closing_double_dollar(bytes, idx.saturating_add(2)) {
                    let token_id = tokens.len();
                    tokens.push(MathToken {
                        kind: MathKind::Display,
                        raw: raw[idx..close_end].to_owned(),
                    });
                    out.push_str(&prefix);
                    out.push(':');
                    out.push_str(&token_id.to_string());
                    out.push('\u{E001}');
                    idx = close_end;
                    continue;
                }
            } else if let Some(close_end) = find_closing_single_dollar(bytes, idx.saturating_add(1))
            {
                let token_id = tokens.len();
                tokens.push(MathToken {
                    kind: MathKind::Inline,
                    raw: raw[idx..close_end].to_owned(),
                });
                out.push_str(&prefix);
                out.push(':');
                out.push_str(&token_id.to_string());
                out.push('\u{E001}');
                idx = close_end;
                continue;
            }
        }

        let next = next_char_boundary(raw, idx);
        out.push_str(&raw[idx..next]);
        idx = next;
    }

    MaskedMarkdown {
        text: out,
        prefix,
        tokens,
    }
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut next = idx.saturating_add(1);
    while next < s.len() && !s.is_char_boundary(next) {
        next = next.saturating_add(1);
    }
    next.min(s.len())
}

/// Split a text node into alternating prose and math sentinel pieces.
pub(crate) fn split_math_sentinels<'a>(
    text: &'a str,
    masked: &'a MaskedMarkdown,
) -> Vec<TextPiece<'a>> {
    if masked.tokens.is_empty() || !text.contains(&masked.prefix) {
        return vec![TextPiece::Text(text)];
    }

    let mut pieces = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&masked.prefix) {
        if pos > 0 {
            pieces.push(TextPiece::Text(&rest[..pos]));
        }
        let after_prefix = &rest[pos.saturating_add(masked.prefix.len())..];
        if let Some(after_colon) = after_prefix.strip_prefix(':')
            && let Some(end_pos) = after_colon.find('\u{E001}')
            && let Ok(token_idx) = after_colon[..end_pos].parse::<usize>()
            && let Some(token) = masked.tokens.get(token_idx)
        {
            pieces.push(TextPiece::Math(token));
            rest = &after_colon[end_pos.saturating_add('\u{E001}'.len_utf8())..];
        } else {
            let step = masked.prefix.len();
            pieces.push(TextPiece::Text(&rest[pos..pos.saturating_add(step)]));
            rest = after_prefix;
        }
    }
    if !rest.is_empty() {
        pieces.push(TextPiece::Text(rest));
    }
    pieces
}

/// Return whether a trimmed prose piece contains translatable alphabetic text.
pub(crate) fn is_translatable_text(piece: &str) -> bool {
    piece.trim().chars().any(char::is_alphabetic)
}

/// Extract ordered translatable segments from a block's raw Markdown.
fn extract_translatable_segments(kind: &BlockKind, raw_markdown: &str) -> Vec<String> {
    if kind.is_protected() {
        return Vec::new();
    }

    let masked = mask_math_spans(raw_markdown);
    let parser = Parser::new_ext(&masked.text, markdown_options());
    let mut segments = Vec::new();
    let mut in_code_block = false;

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            Event::Text(text) if !in_code_block => {
                for piece in split_math_sentinels(&text, &masked) {
                    if let TextPiece::Text(plain) = piece {
                        let trimmed = plain.trim();
                        if is_translatable_text(trimmed) {
                            segments.push(trimmed.to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    segments
}

/// Parse a Markdown document into ordered top-level [`ParsedBlock`]s.
pub fn parse_markdown(source: &str) -> Vec<ParsedBlock> {
    let line_index = LineIndex::new(source);
    let parser = Parser::new_ext(source, markdown_options()).into_offset_iter();
    let mut blocks = Vec::new();

    let mut depth: usize = 0;
    let mut active: Option<(BlockKind, usize)> = None;

    for (event, range) in parser {
        match event {
            Event::Start(tag) => {
                if let Some(kind) = start_top_level_block(&tag, depth) {
                    active = Some((kind, range.start));
                    depth = depth.saturating_add(1);
                } else {
                    depth = depth.saturating_add(1);
                }
            }
            Event::End(tag_end) => {
                depth = depth.saturating_sub(1);
                if active.is_some()
                    && is_matching_block_end(tag_end, depth)
                    && let Some((raw_kind, start_byte)) = active.take()
                {
                    let block =
                        finalize_block(source, &line_index, raw_kind, start_byte, range.end);
                    blocks.push(block);
                }
            }
            Event::Rule if depth == 0 => {
                blocks.push(finalize_block(
                    source,
                    &line_index,
                    BlockKind::ThematicBreak,
                    range.start,
                    range.end,
                ));
            }
            Event::Html(_) if depth == 0 => {
                blocks.push(finalize_block(
                    source,
                    &line_index,
                    BlockKind::RawHtml,
                    range.start,
                    range.end,
                ));
            }
            Event::Text(_) if depth == 0 => {
                let raw = source.get(range.start..range.end).unwrap_or("");
                if !raw.trim().is_empty() {
                    blocks.push(finalize_block(
                        source,
                        &line_index,
                        BlockKind::Paragraph,
                        range.start,
                        range.end,
                    ));
                }
            }
            Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::TaskListMarker(_)
            | Event::Rule
            | Event::Html(_)
            | Event::Text(_) => {}
        }
    }

    blocks
}

fn start_top_level_block(tag: &Tag<'_>, depth: usize) -> Option<BlockKind> {
    match (depth, tag) {
        (0, Tag::Heading { level, .. }) => Some(BlockKind::Heading(heading_level_u8(*level))),
        (0, Tag::Paragraph | Tag::FootnoteDefinition(_)) => Some(BlockKind::Paragraph),
        (1, Tag::Item) => Some(BlockKind::ListItem),
        (0, Tag::BlockQuote(_)) => Some(BlockKind::BlockQuote),
        (0, Tag::Table(_)) => Some(BlockKind::Table),
        (0, Tag::CodeBlock(kind)) => Some(BlockKind::CodeBlock {
            lang: parse_code_lang(kind),
        }),
        (0, Tag::HtmlBlock) => Some(BlockKind::RawHtml),
        _ => None,
    }
}

fn is_matching_block_end(tag_end: TagEnd, depth: usize) -> bool {
    matches!(
        (depth, tag_end),
        (
            0,
            TagEnd::Heading(_)
                | TagEnd::Paragraph
                | TagEnd::FootnoteDefinition
                | TagEnd::BlockQuote(_)
                | TagEnd::Table
                | TagEnd::CodeBlock
                | TagEnd::HtmlBlock,
        ) | (1, TagEnd::Item)
    )
}

fn finalize_block(
    source: &str,
    line_index: &LineIndex,
    raw_kind: BlockKind,
    start_byte: usize,
    end_byte: usize,
) -> ParsedBlock {
    let raw_slice = source.get(start_byte..end_byte).unwrap_or("");
    let kind = if raw_kind == BlockKind::Paragraph && is_display_math_block(raw_slice) {
        BlockKind::MathBlock
    } else {
        raw_kind
    };
    let (start_line, end_line) = line_index.range_to_lines(source, start_byte, end_byte);
    let raw_markdown = raw_slice.to_owned();
    let hash = compute_block_hash(&kind, &raw_markdown);
    let translatable_segments = extract_translatable_segments(&kind, &raw_markdown);

    ParsedBlock {
        hash,
        start_line,
        end_line,
        kind,
        raw_markdown,
        translatable_segments,
    }
}
