//! Markdown block parsing, line mapping, hashing, and inline protection.

use std::borrow::Cow;
use std::collections::BTreeMap;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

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
    /// Footnote definition block (`[^label]: ...`).
    Footnote,
}

impl BlockKind {
    /// Returns a stable string identifier used in content hashes.
    #[must_use]
    pub fn hash_tag(&self) -> Cow<'_, str> {
        match self {
            Self::Heading(level) => Cow::Owned(format!("heading:{level}")),
            Self::Paragraph => Cow::Borrowed("paragraph"),
            Self::ListItem => Cow::Borrowed("list_item"),
            Self::BlockQuote => Cow::Borrowed("blockquote"),
            Self::Table => Cow::Borrowed("table"),
            Self::CodeBlock { lang } => match lang {
                Some(name) => Cow::Owned(format!("code:{name}")),
                None => Cow::Borrowed("code"),
            },
            Self::MathBlock => Cow::Borrowed("math_block"),
            Self::ThematicBreak => Cow::Borrowed("thematic_break"),
            Self::RawHtml => Cow::Borrowed("raw_html"),
            Self::Footnote => Cow::Borrowed("footnote"),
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
            Self::Footnote => "footnote",
        }
    }

    /// Returns whether this block kind is excluded from translation.
    #[must_use]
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
    /// `blake3` hex digest computed from `kind`, `raw_markdown`, `link_defs`, and list item number.
    pub hash: String,
    /// Zero-based inclusive starting line number in the source document.
    pub start_line: u32,
    /// Zero-based inclusive ending line number in the source document.
    pub end_line: u32,
    /// Structural block category.
    pub kind: BlockKind,
    /// Sequential 1-based ordinal for items inside a top-level ordered list (`<ol start="...">`).
    pub ordered_item_number: Option<u64>,
    /// Exact source slice for this block.
    pub raw_markdown: String,
    /// Document-level link reference definitions referenced by this block.
    pub link_defs: String,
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

/// Context distinguishing link targets from image sources during URL sanitization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlKind {
    /// Hyperlink `href` target (allows `http://`, `https://`, `mailto:`, and relative URLs).
    Link,
    /// Image `src` target (allows `http://`, `https://`, and relative URLs).
    Image,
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

/// Check whether a link or image URL uses an allowlisted safe scheme.
///
/// Allows fragments (`#...`), relative paths/queries (no `:` before `/`, `?`, or `#`),
/// `http://`, `https://`, and `mailto:` (links only). Rejects protocol-relative URLs
/// (`//...`) and all other schemes (`javascript:`, `vbscript:`, `data:`, `command:`,
/// `file:`, `vscode:`, etc.), stripping ASCII and Unicode whitespace/control characters
/// before inspection.
pub(crate) fn is_safe_url(url: &str, kind: UrlKind) -> bool {
    let cleaned: Cow<'_, str> = if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        Cow::Owned(
            url.chars()
                .filter(|ch| !ch.is_control() && !ch.is_whitespace())
                .collect(),
        )
    } else {
        Cow::Borrowed(url)
    };

    let s = cleaned.as_ref();
    if s.is_empty() {
        return false;
    }
    if s.starts_with('#') {
        return true;
    }
    if s.starts_with("//") || s.starts_with("/\\") || s.starts_with("\\/") || s.starts_with("\\\\")
    {
        return false;
    }

    let Some(colon_pos) = s.find(':') else {
        return true;
    };
    let delim_pos = s.find(['/', '?', '#']);
    if let Some(delim) = delim_pos
        && delim < colon_pos
    {
        // A path/query/fragment delimiter appears before ':', so this is a relative URL.
        return true;
    }

    let scheme = &s[..colon_pos];
    let rest = &s[colon_pos.saturating_add(1)..];
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        return rest.starts_with("//");
    }
    if scheme.eq_ignore_ascii_case("mailto") {
        return matches!(kind, UrlKind::Link);
    }
    false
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

pub(crate) fn parse_code_lang(kind: &CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Indented => None,
        CodeBlockKind::Fenced(info) => info
            .split_whitespace()
            .next()
            .filter(|tok| !tok.is_empty())
            .map(str::to_owned),
    }
}

fn compute_block_hash(
    kind: &BlockKind,
    raw_markdown: &str,
    link_defs: &str,
    ordered_item_number: Option<u64>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(kind.hash_tag().as_bytes());
    if let Some(num) = ordered_item_number {
        hasher.update(b"\0ol\0");
        hasher.update(&num.to_le_bytes());
    }
    hasher.update(b"\0");
    hasher.update(raw_markdown.as_bytes());
    if !link_defs.is_empty() {
        hasher.update(b"\0defs\0");
        hasher.update(link_defs.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn is_escaped_at(bytes: &[u8], pos: usize) -> bool {
    let mut backslashes: usize = 0;
    let mut idx = pos;
    while idx > 0 {
        idx = idx.saturating_sub(1);
        if bytes[idx] == b'\\' {
            backslashes = backslashes.saturating_add(1);
        } else {
            break;
        }
    }
    backslashes % 2 == 1
}

fn is_display_math_block(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 4 || !trimmed.starts_with("$$") || !trimmed.ends_with("$$") {
        return false;
    }
    let close_start = trimmed.len().saturating_sub(2);
    if is_escaped_at(trimmed.as_bytes(), close_start) {
        return false;
    }
    let inner = &trimmed[2..close_start];
    !inner.trim().is_empty() && find_closing_double_dollar(inner.as_bytes(), 0).is_none()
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

fn is_blank_line_ahead(bytes: &[u8], nl_pos: usize) -> bool {
    let mut idx = nl_pos.saturating_add(1);
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' | b'\t' | b'>' => idx = idx.saturating_add(1),
            b'\r' | b'\n' => return true,
            _ => return false,
        }
    }
    true
}

fn find_closing_backticks(bytes: &[u8], start: usize, run_len: usize) -> Option<usize> {
    let mut idx = start;
    while idx < bytes.len() {
        if bytes[idx] == b'\n' && is_blank_line_ahead(bytes, idx) {
            return None;
        }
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
        if bytes[idx] == b'\n' && is_blank_line_ahead(bytes, idx) {
            return None;
        }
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

fn find_closing_single_dollar(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    if start >= limit || bytes[start].is_ascii_whitespace() {
        return None;
    }
    let mut idx = start;
    while idx < limit {
        if bytes[idx] == b'\n' || bytes[idx] == b'\r' {
            return None;
        }
        if bytes[idx] == b'\\' {
            idx = idx.saturating_add(2);
            continue;
        }
        if bytes[idx] == b'$' {
            let prev_ws = idx > start && bytes[idx.saturating_sub(1)].is_ascii_whitespace();
            let next_dollar = idx.saturating_add(1) < limit && bytes[idx.saturating_add(1)] == b'$';
            let next_digit =
                idx.saturating_add(1) < limit && bytes[idx.saturating_add(1)].is_ascii_digit();
            if idx > start && !prev_ws && !next_dollar && !next_digit {
                return Some(idx.saturating_add(1));
            }
            return None;
        }
        idx = idx.saturating_add(1);
    }
    None
}

#[derive(Clone, Copy)]
struct FenceState {
    ch: u8,
    len: usize,
    bq_depth: usize,
    content_col: usize,
}

fn parse_list_item_content_col(
    bytes: &[u8],
    start: usize,
    line_end: usize,
    base_col: usize,
) -> Option<usize> {
    let (indent, pos) = leading_indent_cols(bytes, start, line_end);
    if indent >= base_col.saturating_add(4) || pos >= line_end {
        return None;
    }
    let after_marker = match bytes[pos] {
        b'-' | b'*' | b'+' => pos.saturating_add(1),
        b'0'..=b'9' => {
            let mut p = pos;
            while p < line_end && bytes[p].is_ascii_digit() && p - pos < 9 {
                p = p.saturating_add(1);
            }
            if p < line_end && matches!(bytes[p], b'.' | b')') {
                p.saturating_add(1)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    if after_marker >= line_end || !matches!(bytes[after_marker], b' ' | b'\t') {
        return None;
    }
    let (post_ws, _) = leading_indent_cols(bytes, after_marker, line_end);
    let marker_w = after_marker - pos;
    let content_indent = if post_ws >= 5 { 1 } else { post_ws };
    Some(
        indent
            .saturating_add(marker_w)
            .saturating_add(content_indent),
    )
}

fn update_list_stack(
    bytes: &[u8],
    stripped: usize,
    line_end: usize,
    list_stack: &mut Vec<usize>,
) -> usize {
    let (indent, _) = leading_indent_cols(bytes, stripped, line_end);
    while let Some(&top) = list_stack.last() {
        if indent < top {
            list_stack.pop();
        } else {
            break;
        }
    }
    let base_col = list_stack.last().copied().unwrap_or(0);
    if let Some(new_col) = parse_list_item_content_col(bytes, stripped, line_end, base_col) {
        list_stack.push(new_col);
        return new_col;
    }
    base_col
}

/// Strip leading `CommonMark` blockquote markers (`>` with up to 3 spaces) from a line.
/// Returns `(blockquote_depth, byte_offset_of_line_body)`.
fn strip_blockquote_prefix(bytes: &[u8], start: usize, line_end: usize) -> (usize, usize) {
    let mut pos = start;
    let mut depth: usize = 0;
    while pos < line_end {
        let mut probe = pos;
        let mut spaces: usize = 0;
        while probe < line_end && bytes[probe] == b' ' && spaces < 3 {
            probe = probe.saturating_add(1);
            spaces = spaces.saturating_add(1);
        }
        if probe < line_end && bytes[probe] == b'>' {
            depth = depth.saturating_add(1);
            pos = probe.saturating_add(1);
            if pos < line_end && bytes[pos] == b' ' {
                pos = pos.saturating_add(1);
            }
        } else {
            break;
        }
    }
    (depth, pos)
}

fn leading_indent_cols(bytes: &[u8], start: usize, line_end: usize) -> (usize, usize) {
    let mut pos = start;
    let mut cols: usize = 0;
    while pos < line_end {
        match bytes[pos] {
            b' ' => {
                cols = cols.saturating_add(1);
                pos = pos.saturating_add(1);
            }
            b'\t' => {
                cols = cols.saturating_add(4 - (cols % 4));
                pos = pos.saturating_add(1);
            }
            _ => break,
        }
    }
    (cols, pos)
}

fn parse_opening_fence(
    bytes: &[u8],
    start: usize,
    line_end: usize,
    max_indent: usize,
) -> Option<(u8, usize)> {
    let (indent, pos) = leading_indent_cols(bytes, start, line_end);
    if indent > max_indent || pos >= line_end {
        return None;
    }
    let ch = bytes[pos];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = count_run(bytes, pos, ch);
    if len < 3 {
        return None;
    }
    // CommonMark: backtick fence info strings cannot contain backticks.
    if ch == b'`' && bytes[pos.saturating_add(len)..line_end].contains(&b'`') {
        return None;
    }
    Some((ch, len))
}

fn is_closing_fence(bytes: &[u8], start: usize, line_end: usize, fence: FenceState) -> bool {
    let (indent, pos) = leading_indent_cols(bytes, start, line_end);
    if indent > fence.content_col.saturating_add(3) || pos >= line_end || bytes[pos] != fence.ch {
        return false;
    }
    let len = count_run(bytes, pos, fence.ch);
    len >= fence.len
        && bytes[pos.saturating_add(len)..line_end]
            .iter()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r'))
}

fn is_blank_slice(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes[start..end]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn find_link_dest_end(bytes: &[u8], open_paren: usize, limit: usize) -> Option<usize> {
    let mut idx = open_paren.saturating_add(1);
    let mut paren_depth: usize = 1;
    while idx < limit {
        match bytes[idx] {
            b'\\' if idx.saturating_add(1) < limit => {
                idx = idx.saturating_add(2);
            }
            b'(' => {
                paren_depth = paren_depth.saturating_add(1);
                idx = idx.saturating_add(1);
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                idx = idx.saturating_add(1);
                if paren_depth == 0 {
                    return Some(idx);
                }
            }
            _ => {
                idx = idx.saturating_add(1);
            }
        }
    }
    None
}

fn find_html_or_autolink_end(bytes: &[u8], open_angle: usize, limit: usize) -> Option<usize> {
    let next = open_angle.saturating_add(1);
    if next >= limit {
        return None;
    }
    let slice = &bytes[next..limit];
    // 1. HTML comment: <!-- ... -->
    if slice.starts_with(b"!--") {
        let rel = slice[3..].windows(3).position(|w| w == b"-->")?;
        return Some(next + 3 + rel + 3);
    }
    // 2. CDATA section: <![CDATA[ ... ]]>
    if slice.starts_with(b"![CDATA[") {
        let rel = slice[8..].windows(3).position(|w| w == b"]]>")?;
        return Some(next + 8 + rel + 3);
    }
    // 3. Processing instruction: <? ... ?>
    if slice.first() == Some(&b'?') {
        let rel = slice[1..].windows(2).position(|w| w == b"?>")?;
        return Some(next + 1 + rel + 2);
    }
    // 4. HTML declaration: <!NAME ...>
    if slice.first() == Some(&b'!') && slice.get(1).is_some_and(u8::is_ascii_alphabetic) {
        let rel = slice[2..].iter().position(|&b| b == b'>')?;
        return Some(next + 2 + rel + 1);
    }
    // 5. CommonMark URI or email autolink
    if let Some(end) = find_autolink_end(bytes, next, limit) {
        return Some(end);
    }
    // 6. CommonMark closing or opening HTML tag
    find_html_tag_end(bytes, next, limit)
}

fn find_autolink_end(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    let close_rel = bytes[start..limit].iter().position(|&b| b == b'>')?;
    let inner = &bytes[start..start + close_rel];
    if inner.is_empty() || inner.iter().any(|&b| b <= b' ' || b == b'<') {
        return None;
    }
    // URI autolink: scheme (2..=32 chars) followed by ':'
    if let Some(colon) = inner.iter().position(|&b| b == b':')
        && (2..=32).contains(&colon)
        && inner[0].is_ascii_alphabetic()
        && inner[1..colon]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Some(start + close_rel + 1);
    }
    // Email autolink: local@domain
    if let Some(at) = inner.iter().position(|&b| b == b'@')
        && at > 0
        && at + 1 < inner.len()
        && inner[at + 1..].contains(&b'.')
        && inner[at + 1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Some(start + close_rel + 1);
    }
    None
}

fn find_html_tag_end(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    let mut idx = start;
    if idx >= limit {
        return None;
    }
    let is_closing = bytes[idx] == b'/';
    if is_closing {
        idx = idx.saturating_add(1);
    }
    if idx >= limit || !bytes[idx].is_ascii_alphabetic() {
        return None;
    }
    idx = idx.saturating_add(1);
    while idx < limit && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'-') {
        idx = idx.saturating_add(1);
    }
    if is_closing {
        while idx < limit && matches!(bytes[idx], b' ' | b'\t') {
            idx = idx.saturating_add(1);
        }
        return (idx < limit && bytes[idx] == b'>').then_some(idx.saturating_add(1));
    }
    loop {
        let mut saw_ws = false;
        while idx < limit && matches!(bytes[idx], b' ' | b'\t') {
            saw_ws = true;
            idx = idx.saturating_add(1);
        }
        if idx >= limit {
            return None;
        }
        if bytes[idx] == b'>' {
            return Some(idx.saturating_add(1));
        }
        if bytes[idx] == b'/' && bytes.get(idx + 1) == Some(&b'>') {
            return Some(idx.saturating_add(2));
        }
        if !saw_ws {
            return None;
        }
        // Attribute name
        if !(bytes[idx].is_ascii_alphabetic() || matches!(bytes[idx], b'_' | b':')) {
            return None;
        }
        idx = idx.saturating_add(1);
        while idx < limit
            && (bytes[idx].is_ascii_alphanumeric()
                || matches!(bytes[idx], b'_' | b'.' | b':' | b'-'))
        {
            idx = idx.saturating_add(1);
        }
        let mut after_name = idx;
        while after_name < limit && matches!(bytes[after_name], b' ' | b'\t') {
            after_name = after_name.saturating_add(1);
        }
        if after_name < limit && bytes[after_name] == b'=' {
            idx = after_name.saturating_add(1);
            while idx < limit && matches!(bytes[idx], b' ' | b'\t') {
                idx = idx.saturating_add(1);
            }
            if idx >= limit {
                return None;
            }
            if let q @ (b'"' | b'\'') = bytes[idx] {
                idx = idx.saturating_add(1);
                while idx < limit && bytes[idx] != q {
                    idx = idx.saturating_add(1);
                }
                if idx >= limit {
                    return None;
                }
                idx = idx.saturating_add(1);
            } else {
                let val_start = idx;
                while idx < limit
                    && !matches!(
                        bytes[idx],
                        b' ' | b'\t' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
                    )
                {
                    idx = idx.saturating_add(1);
                }
                if idx == val_start {
                    return None;
                }
            }
        }
    }
}

fn is_link_def_line(bytes: &[u8], start: usize, line_end: usize) -> bool {
    let (indent, mut pos) = leading_indent_cols(bytes, start, line_end);
    if indent >= 4 || pos >= line_end || bytes[pos] != b'[' {
        return false;
    }
    pos = pos.saturating_add(1);
    // Reject footnote definitions [^label]:
    if pos < line_end && bytes[pos] == b'^' {
        return false;
    }
    let label_start = pos;
    while pos < line_end {
        if bytes[pos] == b'\\' && pos.saturating_add(1) < line_end {
            pos = pos.saturating_add(2);
            continue;
        }
        if bytes[pos] == b'[' {
            return false;
        }
        if bytes[pos] == b']' {
            if pos == label_start || pos.saturating_add(1) >= line_end || bytes[pos + 1] != b':' {
                return false;
            }
            let mut dest = pos.saturating_add(2);
            while dest < line_end && matches!(bytes[dest], b' ' | b'\t') {
                dest = dest.saturating_add(1);
            }
            if dest >= line_end || bytes[dest] == b'\r' {
                return false;
            }
            if bytes[dest] == b'<' {
                let mut p = dest.saturating_add(1);
                while p < line_end {
                    match bytes[p] {
                        b'\\' if p + 1 < line_end => p = p.saturating_add(2),
                        b'<' | b'\n' | b'\r' => return false,
                        b'>' => return true,
                        _ => p = p.saturating_add(1),
                    }
                }
                return false;
            }
            let mut p = dest;
            let mut paren_depth = 0_usize;
            while p < line_end && !matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                let b = bytes[p];
                if b < 0x20 || b == 0x7F {
                    return false;
                }
                if b == b'\\' && p + 1 < line_end {
                    p = p.saturating_add(2);
                    continue;
                }
                if b == b'(' {
                    paren_depth = paren_depth.saturating_add(1);
                } else if b == b')' {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                p = p.saturating_add(1);
            }
            return p > dest && paren_depth == 0;
        }
        pos = pos.saturating_add(1);
    }
    false
}

/// Mask `$$...$$` and `$...$` spans outside fenced/indented code blocks, inline code,
/// link/image destinations, link reference definitions, and HTML tags/autolinks.
pub(crate) fn mask_math_spans(raw: &str) -> MaskedMarkdown {
    let prefix = choose_sentinel_prefix(raw);
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut tokens = Vec::new();
    let mut fence: Option<FenceState> = None;
    let mut list_stack: Vec<usize> = Vec::new();
    let mut prev_line_blank = true;
    let mut in_indented_code = false;
    let mut at_line_start = true;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| pos.saturating_add(rel));
        let line_end_with_nl = (line_end.saturating_add(1)).min(bytes.len());

        let body_start = if at_line_start {
            let (bq_depth, stripped) = strip_blockquote_prefix(bytes, pos, line_end);

            if let Some(active_fence) = fence {
                if bq_depth < active_fence.bq_depth {
                    fence = None;
                } else {
                    out.push_str(&raw[pos..line_end_with_nl]);
                    if bq_depth == active_fence.bq_depth
                        && is_closing_fence(bytes, stripped, line_end, active_fence)
                    {
                        fence = None;
                    }
                    pos = line_end_with_nl;
                    prev_line_blank = false;
                    in_indented_code = false;
                    continue;
                }
            }

            if is_blank_slice(bytes, stripped, line_end) {
                out.push_str(&raw[pos..line_end_with_nl]);
                pos = line_end_with_nl;
                prev_line_blank = true;
                in_indented_code = false;
                continue;
            }

            let content_col = update_list_stack(bytes, stripped, line_end, &mut list_stack);
            let max_fence_indent = content_col.saturating_add(3);
            if let Some((ch, len)) =
                parse_opening_fence(bytes, stripped, line_end, max_fence_indent)
            {
                out.push_str(&raw[pos..line_end_with_nl]);
                fence = Some(FenceState {
                    ch,
                    len,
                    bq_depth,
                    content_col,
                });
                pos = line_end_with_nl;
                prev_line_blank = false;
                in_indented_code = false;
                continue;
            }

            let (indent, _) = leading_indent_cols(bytes, stripped, line_end);
            if indent >= content_col.saturating_add(4) && (prev_line_blank || in_indented_code) {
                out.push_str(&raw[pos..line_end_with_nl]);
                pos = line_end_with_nl;
                prev_line_blank = false;
                in_indented_code = true;
                continue;
            }

            if is_link_def_line(bytes, stripped, line_end) {
                out.push_str(&raw[pos..line_end_with_nl]);
                pos = line_end_with_nl;
                prev_line_blank = false;
                in_indented_code = false;
                continue;
            }

            prev_line_blank = false;
            in_indented_code = false;
            out.push_str(&raw[pos..stripped]);
            stripped
        } else {
            // Resumed mid-line after multi-line `...` or $$...$$ closed: skip start-of-line checks.
            prev_line_blank = false;
            in_indented_code = false;
            pos
        };

        let next_pos = mask_inline_line(
            raw,
            body_start,
            line_end,
            line_end_with_nl,
            &prefix,
            &mut out,
            &mut tokens,
        );
        at_line_start = next_pos == line_end_with_nl;
        pos = next_pos;
    }

    MaskedMarkdown {
        text: out,
        prefix,
        tokens,
    }
}

/// Scan a single non-code line for inline math, skipping escapes, code spans,
/// link/image destinations, and HTML tags/autolinks. Returns the next byte offset to process.
fn mask_inline_line(
    raw: &str,
    body_start: usize,
    line_end: usize,
    line_end_with_nl: usize,
    prefix: &str,
    out: &mut String,
    tokens: &mut Vec<MathToken>,
) -> usize {
    let bytes = raw.as_bytes();
    let mut idx = body_start;
    while idx < line_end {
        if bytes[idx] == b'\\' && idx.saturating_add(1) < line_end {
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
                if close_end > line_end {
                    return close_end;
                }
                idx = close_end;
                continue;
            }
            out.push_str(&raw[idx..idx.saturating_add(run_len)]);
            idx = idx.saturating_add(run_len);
            continue;
        }

        if bytes[idx] == b']'
            && idx.saturating_add(1) < line_end
            && bytes[idx.saturating_add(1)] == b'('
            && let Some(dest_end) = find_link_dest_end(bytes, idx.saturating_add(1), line_end)
        {
            out.push_str(&raw[idx..dest_end]);
            idx = dest_end;
            continue;
        }

        if bytes[idx] == b'<'
            && let Some(tag_end) = find_html_or_autolink_end(bytes, idx, line_end)
        {
            out.push_str(&raw[idx..tag_end]);
            idx = tag_end;
            continue;
        }

        if bytes[idx] == b'$' {
            let run_len = count_run(bytes, idx, b'$');
            if run_len >= 2 {
                if run_len == 2
                    && let Some(close_end) =
                        find_closing_double_dollar(bytes, idx.saturating_add(2))
                {
                    push_sentinel(out, tokens, prefix, MathKind::Display, &raw[idx..close_end]);
                    if close_end > line_end {
                        return close_end;
                    }
                    idx = close_end;
                    continue;
                }
                // Emit the full consecutive '$' run so an unclosed '$$' never gets
                // re-scanned as an inline single '$'.
                out.push_str(&raw[idx..idx.saturating_add(run_len)]);
                idx = idx.saturating_add(run_len);
                continue;
            }
            if let Some(close_end) =
                find_closing_single_dollar(bytes, idx.saturating_add(1), line_end)
            {
                push_sentinel(out, tokens, prefix, MathKind::Inline, &raw[idx..close_end]);
                idx = close_end;
                continue;
            }
        }

        let next = next_char_boundary(raw, idx);
        out.push_str(&raw[idx..next]);
        idx = next;
    }

    out.push_str(&raw[line_end..line_end_with_nl]);
    line_end_with_nl
}

fn push_sentinel(
    out: &mut String,
    tokens: &mut Vec<MathToken>,
    prefix: &str,
    kind: MathKind,
    raw_span: &str,
) {
    let token_id = tokens.len();
    tokens.push(MathToken {
        kind,
        raw: raw_span.to_owned(),
    });
    out.push_str(prefix);
    out.push(':');
    out.push_str(&token_id.to_string());
    out.push('\u{E001}');
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    s.get(idx..)
        .and_then(|rest| rest.chars().next())
        .map_or(s.len(), |ch| idx.saturating_add(ch.len_utf8()))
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

/// Restore any math sentinels found in a non-prose AST field (URL, title, code, HTML).
pub(crate) fn unshield_math_text<'a>(text: &'a str, masked: &MaskedMarkdown) -> Cow<'a, str> {
    if masked.tokens.is_empty() || !text.contains(&masked.prefix) {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    for piece in split_math_sentinels(text, masked) {
        match piece {
            TextPiece::Text(plain) => out.push_str(plain),
            TextPiece::Math(token) => out.push_str(&token.raw),
        }
    }
    Cow::Owned(out)
}

/// Append document-level link reference definitions after math masking so URLs in
/// definitions are never scanned for math spans.
pub(crate) fn with_link_defs<'a>(masked_text: &'a str, link_defs: &str) -> Cow<'a, str> {
    if link_defs.is_empty() {
        Cow::Borrowed(masked_text)
    } else {
        let mut combined = String::with_capacity(
            masked_text
                .len()
                .saturating_add(link_defs.len())
                .saturating_add(2),
        );
        combined.push_str(masked_text);
        combined.push_str("\n\n");
        combined.push_str(link_defs);
        Cow::Owned(combined)
    }
}

/// Return whether a trimmed prose piece contains translatable alphabetic text.
pub(crate) fn is_translatable_text(piece: &str) -> bool {
    piece.trim().chars().any(char::is_alphabetic)
}

/// Extract ordered translatable segments from a block's raw Markdown.
fn extract_translatable_segments(
    kind: &BlockKind,
    raw_markdown: &str,
    link_defs: &str,
) -> Vec<String> {
    if kind.is_protected() {
        return Vec::new();
    }

    let masked = mask_math_spans(raw_markdown);
    let full_text = with_link_defs(&masked.text, link_defs);
    let parser = Parser::new_ext(&full_text, markdown_options());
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

/// Normalize a `CommonMark` link reference label (trim, collapse ASCII whitespace, lowercase).
fn normalize_ref_label(label: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in label.trim().chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// Collect document-level link reference definitions `[label]: dest "title"` from `source`.
fn collect_link_defs(source: &str) -> BTreeMap<String, String> {
    let parser = Parser::new_ext(source, markdown_options());
    let mut defs = BTreeMap::new();
    for (label, def) in parser.reference_definitions().iter() {
        let norm = normalize_ref_label(label);
        if norm.is_empty() || defs.contains_key(&norm) {
            continue;
        }
        // Always synthesize a clean single-line top-level definition rather than slicing
        // raw `def.span`, which may carry blockquote `>` prefixes or multiline indentation.
        defs.insert(
            norm,
            format_link_def(label, &def.dest, def.title.as_deref()),
        );
    }
    defs
}

fn format_link_def(label: &str, dest: &str, title: Option<&str>) -> String {
    let clean_label = label.replace(['\r', '\n'], " ");
    let escaped_dest = dest
        .replace('\\', "\\\\")
        .replace('<', "\\<")
        .replace('>', "\\>")
        .replace(['\r', '\n'], "");
    match title.filter(|t| !t.is_empty()) {
        Some(t) => {
            let escaped_title = t
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace(['\r', '\n'], " ");
            format!("[{clean_label}]: <{escaped_dest}> \"{escaped_title}\"")
        }
        None => format!("[{clean_label}]: <{escaped_dest}>"),
    }
}

/// Extract referenced link definitions for a single block in deterministic sorted order,
/// ignoring bracketed text inside fenced code blocks, indented code blocks, and inline code spans.
fn extract_block_link_defs(raw_markdown: &str, all_defs: &BTreeMap<String, String>) -> String {
    if all_defs.is_empty() || !raw_markdown.contains('[') {
        return String::new();
    }

    let mut matched = BTreeMap::new();
    let bytes = raw_markdown.as_bytes();
    let mut fence: Option<FenceState> = None;
    let mut list_stack: Vec<usize> = Vec::new();
    let mut prev_line_blank = true;
    let mut in_indented_code = false;
    let mut at_line_start = true;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| pos.saturating_add(rel));
        let line_end_with_nl = (line_end.saturating_add(1)).min(bytes.len());

        let body_start = if at_line_start {
            let Some(stripped) = advance_non_code_line(
                bytes,
                pos,
                line_end,
                &mut fence,
                &mut list_stack,
                &mut prev_line_blank,
                &mut in_indented_code,
            ) else {
                pos = line_end_with_nl;
                continue;
            };
            stripped
        } else {
            prev_line_blank = false;
            in_indented_code = false;
            pos
        };

        let next_pos = scan_link_refs_in_line(
            raw_markdown,
            body_start,
            line_end,
            line_end_with_nl,
            all_defs,
            &mut matched,
        );
        at_line_start = next_pos == line_end_with_nl;
        pos = next_pos;
    }

    join_matched_link_defs(&matched)
}

fn advance_non_code_line(
    bytes: &[u8],
    pos: usize,
    line_end: usize,
    fence: &mut Option<FenceState>,
    list_stack: &mut Vec<usize>,
    prev_line_blank: &mut bool,
    in_indented_code: &mut bool,
) -> Option<usize> {
    let (bq_depth, stripped) = strip_blockquote_prefix(bytes, pos, line_end);
    if let Some(active_fence) = *fence {
        if bq_depth < active_fence.bq_depth {
            *fence = None;
        } else {
            if bq_depth == active_fence.bq_depth
                && is_closing_fence(bytes, stripped, line_end, active_fence)
            {
                *fence = None;
            }
            *prev_line_blank = false;
            *in_indented_code = false;
            return None;
        }
    }
    if is_blank_slice(bytes, stripped, line_end) {
        *prev_line_blank = true;
        *in_indented_code = false;
        return None;
    }
    let content_col = update_list_stack(bytes, stripped, line_end, list_stack);
    let max_fence_indent = content_col.saturating_add(3);
    if let Some((ch, len)) = parse_opening_fence(bytes, stripped, line_end, max_fence_indent) {
        *fence = Some(FenceState {
            ch,
            len,
            bq_depth,
            content_col,
        });
        *prev_line_blank = false;
        *in_indented_code = false;
        return None;
    }
    let (indent, _) = leading_indent_cols(bytes, stripped, line_end);
    if indent >= content_col.saturating_add(4) && (*prev_line_blank || *in_indented_code) {
        *prev_line_blank = false;
        *in_indented_code = true;
        return None;
    }
    *prev_line_blank = false;
    *in_indented_code = false;
    Some(stripped)
}

fn scan_link_refs_in_line<'a>(
    raw_markdown: &str,
    body_start: usize,
    line_end: usize,
    line_end_with_nl: usize,
    all_defs: &'a BTreeMap<String, String>,
    matched: &mut BTreeMap<String, &'a str>,
) -> usize {
    let bytes = raw_markdown.as_bytes();
    let mut idx = body_start;
    while idx < line_end {
        if bytes[idx] == b'\\' && idx.saturating_add(1) < line_end {
            idx = next_char_boundary(raw_markdown, idx.saturating_add(1));
            continue;
        }
        if bytes[idx] == b'`' {
            let run_len = count_run(bytes, idx, b'`');
            if let Some(close_end) =
                find_closing_backticks(bytes, idx.saturating_add(run_len), run_len)
            {
                if close_end > line_end {
                    return close_end;
                }
                idx = close_end;
                continue;
            }
            idx = idx.saturating_add(run_len);
            continue;
        }
        if bytes[idx] == b'[' {
            let start = idx.saturating_add(1);
            let mut end = start;
            while end < bytes.len() {
                if bytes[end] == b'\\' && end.saturating_add(1) < bytes.len() {
                    end = next_char_boundary(raw_markdown, end.saturating_add(1));
                    continue;
                }
                if bytes[end] == b'[' {
                    break;
                }
                if bytes[end] == b']' {
                    break;
                }
                if bytes[end] == b'\n'
                    && (bytes.get(end.saturating_add(1)) == Some(&b'\n')
                        || (bytes.get(end.saturating_add(1)) == Some(&b'\r')
                            && bytes.get(end.saturating_add(2)) == Some(&b'\n')))
                {
                    break;
                }
                end = end.saturating_add(1);
            }
            if end < bytes.len() && bytes[end] == b']' {
                if let Some(slice) = raw_markdown.get(start..end) {
                    let norm = normalize_ref_label(slice);
                    if let Some(def) = all_defs.get(&norm) {
                        matched.entry(norm).or_insert_with(|| def.as_str());
                    }
                }
                if end >= line_end {
                    return end.saturating_add(1);
                }
                idx = end.saturating_add(1);
                continue;
            }
        }
        idx = next_char_boundary(raw_markdown, idx);
    }
    line_end_with_nl
}

fn join_matched_link_defs(matched: &BTreeMap<String, &str>) -> String {
    if matched.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (i, def) in matched.values().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(def);
    }
    out
}

/// Parse a Markdown document into ordered top-level [`ParsedBlock`]s.
pub fn parse_markdown(source: &str) -> Vec<ParsedBlock> {
    let line_index = LineIndex::new(source);
    let all_link_defs = collect_link_defs(source);
    let parser = Parser::new_ext(source, markdown_options()).into_offset_iter();
    let mut blocks = Vec::new();

    let mut depth: usize = 0;
    let mut top_level_ol_next: Option<u64> = None;
    let mut active: Option<(BlockKind, usize, Option<u64>)> = None;

    for (event, range) in parser {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    top_level_ol_next = next_ol_start(&tag, top_level_ol_next);
                }
                if let Some(kind) = start_top_level_block(&tag, depth) {
                    let ordered_item_number = take_item_number(&kind, &mut top_level_ol_next);
                    active = Some((kind, range.start, ordered_item_number));
                }
                depth = depth.saturating_add(1);
            }
            Event::End(tag_end) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && matches!(tag_end, TagEnd::List(_)) {
                    top_level_ol_next = None;
                }
                if is_matching_block_end(tag_end, depth)
                    && let Some((raw_kind, start_byte, ordered_item_number)) = active.take()
                {
                    let block = finalize_block(
                        source,
                        &line_index,
                        &all_link_defs,
                        raw_kind,
                        start_byte,
                        range.end,
                        ordered_item_number,
                    );
                    blocks.push(block);
                }
            }
            Event::Rule if depth == 0 => {
                blocks.push(finalize_block(
                    source,
                    &line_index,
                    &all_link_defs,
                    BlockKind::ThematicBreak,
                    range.start,
                    range.end,
                    None,
                ));
            }
            Event::Html(_) if depth == 0 => {
                blocks.push(finalize_block(
                    source,
                    &line_index,
                    &all_link_defs,
                    BlockKind::RawHtml,
                    range.start,
                    range.end,
                    None,
                ));
            }
            Event::Text(_) if depth == 0 => {
                let raw = source.get(range.start..range.end).unwrap_or("");
                if !raw.trim().is_empty() {
                    blocks.push(finalize_block(
                        source,
                        &line_index,
                        &all_link_defs,
                        BlockKind::Paragraph,
                        range.start,
                        range.end,
                        None,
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

fn next_ol_start(tag: &Tag<'_>, current: Option<u64>) -> Option<u64> {
    match tag {
        Tag::List(Some(start)) => Some(*start),
        Tag::List(None) => None,
        _ => current,
    }
}

fn take_item_number(kind: &BlockKind, next_num: &mut Option<u64>) -> Option<u64> {
    if *kind != BlockKind::ListItem {
        return None;
    }
    let current = *next_num;
    if let Some(next) = next_num.as_mut() {
        *next = next.saturating_add(1);
    }
    current
}

fn start_top_level_block(tag: &Tag<'_>, depth: usize) -> Option<BlockKind> {
    match (depth, tag) {
        (0, Tag::Heading { level, .. }) => Some(BlockKind::Heading(heading_level_u8(*level))),
        (0, Tag::Paragraph) => Some(BlockKind::Paragraph),
        (0, Tag::FootnoteDefinition(_)) => Some(BlockKind::Footnote),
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
    all_link_defs: &BTreeMap<String, String>,
    raw_kind: BlockKind,
    start_byte: usize,
    end_byte: usize,
    ordered_item_number: Option<u64>,
) -> ParsedBlock {
    let raw_slice = source.get(start_byte..end_byte).unwrap_or("");
    let kind = if raw_kind == BlockKind::Paragraph && is_display_math_block(raw_slice) {
        BlockKind::MathBlock
    } else {
        raw_kind
    };
    let (start_line, end_line) = line_index.range_to_lines(source, start_byte, end_byte);
    let raw_markdown = raw_slice.to_owned();
    let link_defs = if kind.is_protected() {
        String::new()
    } else {
        extract_block_link_defs(&raw_markdown, all_link_defs)
    };
    let hash = compute_block_hash(&kind, &raw_markdown, &link_defs, ordered_item_number);
    let translatable_segments = extract_translatable_segments(&kind, &raw_markdown, &link_defs);

    ParsedBlock {
        hash,
        start_line,
        end_line,
        kind,
        ordered_item_number,
        raw_markdown,
        link_defs,
        translatable_segments,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_def_line_rejects_footnotes_and_invalid_destinations() {
        let valid = b"[ref]: https://example.com \"title\"";
        assert!(is_link_def_line(valid, 0, valid.len()));
        let valid_angle = b"[ref]: <https://example.com/a b>";
        assert!(is_link_def_line(valid_angle, 0, valid_angle.len()));
        let footnote = b"[^note]: not a link def";
        assert!(!is_link_def_line(footnote, 0, footnote.len()));
        let bare = b"[label]:";
        assert!(!is_link_def_line(bare, 0, bare.len()));
        let unbalanced = b"[label]: https://example.com/a)";
        assert!(!is_link_def_line(unbalanced, 0, unbalanced.len()));
    }

    #[test]
    fn masks_math_properly_after_blockquote_fence_exit_and_unclosed_double_dollar() {
        let src = "> ```\n> code $a$\n$b$ outside";
        let masked = mask_math_spans(src);
        assert_eq!(
            masked.tokens.len(),
            1,
            "math on outer line exiting blockquote fence must be masked"
        );
        assert_eq!(masked.tokens[0].raw, "$b$");

        let unclosed = "before $$ and $x$ after";
        let masked2 = mask_math_spans(unclosed);
        assert_eq!(
            masked2.tokens.len(),
            1,
            "unclosed $$ must emit full run and not break following $x$"
        );
        assert_eq!(masked2.tokens[0].raw, "$x$");
    }

    #[test]
    fn html_autolink_rejects_comparisons_and_link_refs_break_on_nested_bracket() {
        let cmp = b"a < b && c > d";
        assert!(find_html_or_autolink_end(cmp, 2, cmp.len()).is_none());
        let tag = b"<span class=\"x\">";
        assert_eq!(
            find_html_or_autolink_end(tag, 0, tag.len()),
            Some(tag.len())
        );
        let auto = b"<https://example.com>";
        assert_eq!(
            find_html_or_autolink_end(auto, 0, auto.len()),
            Some(auto.len())
        );

        let mut all_defs = BTreeMap::new();
        all_defs.insert("b".to_owned(), "[b]: <https://example.com>".to_owned());
        let md = "[a [b]";
        let defs = extract_block_link_defs(md, &all_defs);
        assert!(
            defs.contains("[b]:"),
            "inner bracket scan must find [b] definition: {defs}"
        );
        let mut all_defs2 = BTreeMap::new();
        all_defs2.insert(
            "a [b".to_owned(),
            "[a [b]: <https://example.com>".to_owned(),
        );
        assert!(
            extract_block_link_defs(md, &all_defs2).is_empty(),
            "unescaped [ inside label must break outer scan"
        );
    }

    #[test]
    fn synthesizes_clean_link_defs_and_handles_indented_list_fences() {
        let src = "> [doc]: https://example.com \"hi\"\n\nSee [doc].\n";
        let defs = collect_link_defs(src);
        assert_eq!(
            defs.get("doc").map(String::as_str),
            Some("[doc]: <https://example.com> \"hi\""),
            "synthesized definition must strip blockquote prefix"
        );

        let list_md = "- item\n    ```rust\n    let x = $1$;\n    ```\n";
        let masked = mask_math_spans(list_md);
        assert!(
            masked.tokens.is_empty(),
            "fenced code block aligned inside list item must stay masked"
        );
    }
}
