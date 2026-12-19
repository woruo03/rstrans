//! Quote-aware state-machine fallback lexer for languages without tree-sitter grammars.

use crate::filter::strip_string_quotes;
use crate::line_index::LineIndex;
use crate::merge::{CommentKind, RawComment, StringSpan};
use crate::ts_parser::ExtractedSpans;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SingleQuoteMode {
    Backslash,
    Doubled,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HashBoundary {
    Any,
    LineStartOrSpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoubleQuoteMode {
    Backslash,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewlineBehavior {
    TerminateOnNewline,
    AllowMultiline,
}

#[derive(Debug, Clone)]
struct LexerProfile {
    line_markers: &'static [&'static str],
    block_markers: &'static [(&'static str, &'static str)],
    double_quote: DoubleQuoteMode,
    single_quote: SingleQuoteMode,
    backtick_strings: BacktickMode,
    triple_quotes: TripleQuoteMode,
    hash_boundary: HashBoundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BacktickMode {
    Enabled,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TripleQuoteMode {
    Enabled,
    Disabled,
}

impl LexerProfile {
    fn preset(
        line_markers: &'static [&'static str],
        block_markers: &'static [(&'static str, &'static str)],
        double_quote: DoubleQuoteMode,
        single_quote: SingleQuoteMode,
        backtick_strings: BacktickMode,
        triple_quotes: TripleQuoteMode,
        hash_boundary: HashBoundary,
    ) -> Self {
        Self {
            line_markers,
            block_markers,
            double_quote,
            single_quote,
            backtick_strings,
            triple_quotes,
            hash_boundary,
        }
    }

    fn for_language(language_id: &str) -> Self {
        let id = language_id.trim().to_ascii_lowercase();
        if let Some(profile) = Self::markup_or_data_profile(&id) {
            return profile;
        }
        Self::code_profile(&id)
    }

    fn markup_or_data_profile(id: &str) -> Option<Self> {
        let profile = match id {
            "html" | "xml" | "svg" | "vue" | "svelte" | "markdown" | "md" => Self::preset(
                &[],
                &[("<!--", "-->")],
                DoubleQuoteMode::Disabled,
                SingleQuoteMode::Disabled,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "css" => Self::preset(
                &[],
                &[("/*", "*/")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "yaml" | "yml" | "toml" => Self::preset(
                &["#"],
                &[],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Doubled,
                BacktickMode::Disabled,
                TripleQuoteMode::Enabled,
                HashBoundary::LineStartOrSpace,
            ),
            "ini" | "properties" => Self::preset(
                &[";", "#"],
                &[],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::LineStartOrSpace,
            ),
            _ => return None,
        };
        Some(profile)
    }

    fn code_profile(id: &str) -> Self {
        match id {
            "sql" => Self::preset(
                &["--"],
                &[("/*", "*/")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Doubled,
                BacktickMode::Enabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "lua" => Self::preset(
                &["--"],
                &[("--[[", "]]")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "haskell" | "hs" | "elm" => Self::preset(
                &["--"],
                &[("{-", "-}")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "ruby" | "rb" | "perl" | "pl" | "r" | "makefile" | "dockerfile" | "cmake" | "nix"
            | "terraform" | "hcl" | "graphql" | "elixir" | "ex" | "julia" | "powershell"
            | "ps1" => Self::preset(
                &["#"],
                &[],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Enabled,
                TripleQuoteMode::Enabled,
                HashBoundary::Any,
            ),
            "php" => Self::preset(
                &["//", "#"],
                &[("/**", "*/"), ("/*", "*/")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Enabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "lisp" | "clojure" | "clj" | "scheme" | "elisp" | "asm" | "nasm" => Self::preset(
                &[";;", ";"],
                &[("#|", "|#")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Disabled,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            "latex" | "tex" | "matlab" | "erlang" | "prolog" => Self::preset(
                &["%%", "%"],
                &[],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Disabled,
                BacktickMode::Disabled,
                TripleQuoteMode::Disabled,
                HashBoundary::Any,
            ),
            // C-style default (csharp, kotlin, swift, scss, less, jsonc, dart, scala, etc.)
            _ => Self::preset(
                &["///", "//!", "//"],
                &[("/**", "*/"), ("/*!", "*/"), ("/*", "*/")],
                DoubleQuoteMode::Backslash,
                SingleQuoteMode::Backslash,
                BacktickMode::Enabled,
                TripleQuoteMode::Enabled,
                HashBoundary::Any,
            ),
        }
    }
}

/// Extract comments and string literals using a quote-aware fallback state machine.
pub fn extract_with_fallback(
    language_id: &str,
    text: &str,
    line_index: &LineIndex,
) -> ExtractedSpans {
    let profile = LexerProfile::for_language(language_id);
    let bytes = text.as_bytes();
    let len = bytes.len();

    let mut comments = Vec::new();
    let mut strings = Vec::new();
    let mut pos = 0_usize;

    while pos < len {
        // 1. Triple-quoted strings before single/double quotes.
        if profile.triple_quotes == TripleQuoteMode::Enabled
            && let Some(end) = scan_triple_quote(text, pos, "\"\"\"").or_else(|| {
                (profile.single_quote != SingleQuoteMode::Disabled)
                    .then(|| scan_triple_quote(text, pos, "'''"))
                    .flatten()
            })
        {
            push_string(&mut strings, pos..end, text, line_index);
            pos = end;
            continue;
        }

        // 2. Quoted strings (must win over comment markers so "https://..." stays a string).
        if let Some(end) = try_scan_string(text, bytes, pos, &profile) {
            push_string(&mut strings, pos..end, text, line_index);
            pos = end;
            continue;
        }

        // 3. Block comments (checked before line comments so Lua `--[[` beats `--`).
        if let Some((open, close)) = match_block_open(text, pos, profile.block_markers) {
            let search_start = pos + open.len();
            let end = text[search_start..]
                .find(close)
                .map_or(len, |rel| search_start + rel + close.len());
            let raw = &text[pos..end];
            comments.push(RawComment {
                byte_range: pos..end,
                start_line: line_index.offset_to_position(pos).line,
                end_line: line_index.offset_to_position(end).line,
                kind: CommentKind::Block {
                    open: open.to_owned(),
                    close: close.to_owned(),
                },
                text: raw.to_owned(),
            });
            pos = end;
            continue;
        }

        // 4. Line comments.
        if let Some(marker) = match_line_marker(text, pos, &profile) {
            let mut end = pos + marker.len();
            while end < len && bytes[end] != b'\n' {
                end += 1;
            }
            let content_end = if end > pos && bytes[end - 1] == b'\r' {
                end - 1
            } else {
                end
            };
            let raw = &text[pos..content_end];
            let line = line_index.offset_to_position(pos).line;
            comments.push(RawComment {
                byte_range: pos..content_end,
                start_line: line,
                end_line: line,
                kind: CommentKind::Line {
                    prefix: marker.to_owned(),
                },
                text: raw.to_owned(),
            });
            pos = if end < len { end + 1 } else { end };
            continue;
        }

        pos = next_char_boundary(text, pos);
    }

    ExtractedSpans { comments, strings }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeStyle {
    Backslash,
    Doubled,
}

fn scan_triple_quote(text: &str, start: usize, delim: &str) -> Option<usize> {
    if !text[start..].starts_with(delim) {
        return None;
    }
    let body_start = start + delim.len();
    let bytes = text.as_bytes();
    let mut pos = body_start;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos = next_char_boundary(text, pos + 1);
            continue;
        }
        if text[pos..].starts_with(delim) {
            return Some(pos + delim.len());
        }
        pos = next_char_boundary(text, pos);
    }
    Some(bytes.len())
}

fn try_scan_string(text: &str, bytes: &[u8], pos: usize, profile: &LexerProfile) -> Option<usize> {
    let ch = bytes[pos];
    if ch == b'"' && profile.double_quote != DoubleQuoteMode::Disabled {
        return scan_delimited_string(
            bytes,
            pos,
            b'"',
            EscapeStyle::Backslash,
            NewlineBehavior::TerminateOnNewline,
        );
    }
    if ch == b'\'' && profile.single_quote != SingleQuoteMode::Disabled {
        let escape = match profile.single_quote {
            SingleQuoteMode::Doubled => EscapeStyle::Doubled,
            SingleQuoteMode::Backslash | SingleQuoteMode::Disabled => EscapeStyle::Backslash,
        };
        return scan_delimited_string(
            bytes,
            pos,
            b'\'',
            escape,
            NewlineBehavior::TerminateOnNewline,
        );
    }
    if ch == b'`' && profile.backtick_strings == BacktickMode::Enabled {
        return scan_delimited_string(
            bytes,
            pos,
            b'`',
            EscapeStyle::Backslash,
            NewlineBehavior::AllowMultiline,
        );
    }
    let _ = text;
    None
}

fn scan_delimited_string(
    bytes: &[u8],
    start: usize,
    quote: u8,
    escape: EscapeStyle,
    newline_behavior: NewlineBehavior,
) -> Option<usize> {
    let mut pos = start + 1;
    while pos < bytes.len() {
        let b = bytes[pos];
        if newline_behavior == NewlineBehavior::TerminateOnNewline && (b == b'\n' || b == b'\r') {
            return None;
        }
        match escape {
            EscapeStyle::Backslash if b == b'\\' => {
                pos = (pos + 2).min(bytes.len());
                continue;
            }
            EscapeStyle::Doubled
                if b == quote && pos + 1 < bytes.len() && bytes[pos + 1] == quote =>
            {
                pos += 2;
                continue;
            }
            _ => {}
        }
        if b == quote {
            return Some(pos + 1);
        }
        pos += 1;
    }
    None
}

fn match_block_open<'a>(
    text: &str,
    pos: usize,
    markers: &'a [(&'static str, &'static str)],
) -> Option<(&'a str, &'a str)> {
    let rest = &text[pos..];
    for &(open, close) in markers {
        if rest.starts_with(open) {
            return Some((open, close));
        }
    }
    None
}

fn match_line_marker(text: &str, pos: usize, profile: &LexerProfile) -> Option<&'static str> {
    let rest = &text[pos..];
    for &marker in profile.line_markers {
        if rest.starts_with(marker) {
            if marker == "#" && profile.hash_boundary == HashBoundary::LineStartOrSpace {
                let valid =
                    pos == 0 || matches!(text.as_bytes()[pos - 1], b' ' | b'\t' | b'\n' | b'\r');
                if !valid {
                    continue;
                }
            }
            return Some(marker);
        }
    }
    None
}

fn push_string(
    strings: &mut Vec<StringSpan>,
    byte_range: std::ops::Range<usize>,
    text: &str,
    line_index: &LineIndex,
) {
    if let Some(raw) = text.get(byte_range.start..byte_range.end) {
        strings.push(StringSpan {
            range: line_index.byte_range_to_range(byte_range.start..byte_range.end),
            content: strip_string_quotes(raw).to_owned(),
            raw_text: raw.to_owned(),
            byte_range,
        });
    }
}

fn next_char_boundary(text: &str, pos: usize) -> usize {
    let mut next = pos + 1;
    while next < text.len() && !text.is_char_boundary(next) {
        next += 1;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_csharp_jsonc_and_strings_with_comment_markers() {
        let src = "// C# comment\nvar url = \"https://example.com /* not comment */\";\n/* real block */\n";
        let idx = LineIndex::new(src);
        let cs = extract_with_fallback("csharp", src, &idx);
        assert_eq!(cs.comments.len(), 2, "only 2 real C# comments");
        assert!(
            cs.comments.iter().all(|c| !c.text.contains("example.com")),
            "URL string ignored"
        );

        let jsonc = "{\n  \"endpoint\": \"https://api.example.com\", // real comment\n  \"note\": \"// fake\"\n}\n";
        let j_idx = LineIndex::new(jsonc);
        let j = extract_with_fallback("jsonc", jsonc, &j_idx);
        assert_eq!(j.comments.len(), 1, "only trailing jsonc comment");
        assert_eq!(j.comments[0].text, "// real comment", "exact comment text");
    }

    #[test]
    fn handles_sql_doubled_quotes_and_comments() {
        let src = "SELECT 'it''s -- not a comment' FROM users; -- real sql comment\n/* block */\n";
        let idx = LineIndex::new(src);
        let extracted = extract_with_fallback("sql", src, &idx);
        assert_eq!(
            extracted.comments.len(),
            2,
            "expected -- and /* */ comments"
        );
        assert_eq!(
            extracted.comments[0].text, "-- real sql comment",
            "escaped SQL quote did not break lexer"
        );
    }

    #[test]
    fn handles_lua_block_and_line_comments() {
        let src = "local s = \"-- not lua comment\"\n--[[ block\ncomment ]]\n-- single\n";
        let idx = LineIndex::new(src);
        let extracted = extract_with_fallback("lua", src, &idx);
        assert_eq!(extracted.comments.len(), 2, "block + line lua comments");
        assert_eq!(
            extracted.comments[0].kind,
            CommentKind::Block {
                open: "--[[".to_owned(),
                close: "]]".to_owned(),
            },
            "lua block comment delimiter"
        );
        assert_eq!(extracted.comments[1].text, "-- single", "lua line comment");
    }

    #[test]
    fn handles_yaml_toml_and_html() {
        let yaml = "color: \"#ff00aa\"\nurl: https://example.com#frag\nname: '#not-comment' # real yaml comment\n";
        let y_idx = LineIndex::new(yaml);
        let y = extract_with_fallback("yaml", yaml, &y_idx);
        assert_eq!(y.comments.len(), 1, "only real yaml comment");
        assert_eq!(
            y.comments[0].text, "# real yaml comment",
            "yaml comment text"
        );

        let toml = "url = \"https://example.com#frag\" # real toml comment\n";
        let t_idx = LineIndex::new(toml);
        let t = extract_with_fallback("toml", toml, &t_idx);
        assert_eq!(t.comments.len(), 1, "only real toml comment");

        let html = "<p>It's a \"test</p><!-- real html comment -->\n";
        let h_idx = LineIndex::new(html);
        let h = extract_with_fallback("html", html, &h_idx);
        assert_eq!(h.comments.len(), 1, "only real html comment");
        assert_eq!(
            h.comments[0].text, "<!-- real html comment -->",
            "html apostrophe and stray quote did not swallow comment"
        );

        let yaml_apos = "note: don't break # apostrophe yaml comment\n";
        let apos_idx = LineIndex::new(yaml_apos);
        let apos_extracted = extract_with_fallback("yaml", yaml_apos, &apos_idx);
        assert_eq!(
            apos_extracted.comments.len(),
            1,
            "apostrophe must not swallow yaml comment"
        );
        assert_eq!(
            apos_extracted.comments[0].text, "# apostrophe yaml comment",
            "yaml comment after apostrophe preserved"
        );
    }
}
