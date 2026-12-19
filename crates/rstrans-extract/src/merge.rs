//! Adjacent line-comment merging and lossless write-back formatting.

use std::fmt::Write as _;
use std::ops::Range as ByteRange;

use rstrans_protocol::types::{Position, Range};

use crate::line_index::LineIndex;

/// Syntactic style of a raw extracted comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentKind {
    /// Single-line comment prefixed by a marker such as `//`, `///`, `//!`, `#`, `--`, or `;`.
    Line {
        /// Exact comment delimiter prefix (excluding surrounding whitespace).
        prefix: String,
    },
    /// Delimited block comment such as `/* ... */` or `<!-- ... -->`.
    Block {
        /// Opening delimiter (e.g. `"/*"`, `"/**"`, `"<!--"`).
        open: String,
        /// Closing delimiter (e.g. `"*/"`, `"-->"`).
        close: String,
    },
}

/// Unmerged comment span emitted by tree-sitter or the fallback lexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawComment {
    /// UTF-8 byte range inside the source document (trailing `\r`/`\n` excluded).
    pub byte_range: ByteRange<usize>,
    /// Zero-based starting line number.
    pub start_line: u32,
    /// Zero-based ending line number (inclusive).
    pub end_line: u32,
    /// Comment delimiter style.
    pub kind: CommentKind,
    /// Raw comment source text matching `byte_range`.
    pub text: String,
}

/// Per-line metadata retained so translated comments map back to exact source lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentLineMeta {
    /// Zero-based source line index.
    pub line: u32,
    /// Leading indentation emitted when reconstructing this line.
    pub indent: String,
    /// Comment marker prefix on this line (e.g. `"//"`, `"///"`, `"/*"`, `"*"`).
    pub prefix: String,
    /// UTF-16 range covering this line's comment span (including leading indent for full-line comments).
    pub range: Range,
}

/// Merged logical comment block ready for translation and write-back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBlock {
    /// UTF-8 byte range covering the entire merged block.
    pub byte_range: ByteRange<usize>,
    /// UTF-16 range covering the entire merged block.
    pub range: Range,
    /// Zero-based starting line index.
    pub start_line: u32,
    /// Zero-based ending line index (inclusive).
    pub end_line: u32,
    /// Delimiter style of the comment block.
    pub kind: CommentKind,
    /// Leading indentation shared by the block (empty for trailing inline comments).
    pub indent: String,
    /// Extracted natural-language content with comment markers stripped.
    ///
    /// Paragraph breaks from blank comment lines are preserved as `"\n\n"`.
    pub clean_text: String,
    /// Original line-by-line metadata aligned with source lines.
    pub original_lines: Vec<CommentLineMeta>,
}

/// Unquoted string literal span extracted from a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringSpan {
    /// UTF-8 byte range of the full literal token (including quotes).
    pub byte_range: ByteRange<usize>,
    /// UTF-16 range of the full literal token.
    pub range: Range,
    /// Raw literal text including outer quotes/prefixes.
    pub raw_text: String,
    /// Literal text with outer quotes/prefixes stripped.
    pub content: String,
}

#[derive(Debug, Clone)]
struct PendingLine {
    raw: RawComment,
    indent: String,
    prefix: String,
    body: String,
    line_range: Range,
    block_byte_start: usize,
    placement: LinePlacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinePlacement {
    FullLine,
    TrailingInline,
}

/// Merge adjacent single-line comments sharing the same indentation and prefix style.
///
/// Blank comment lines inside a contiguous block are kept as paragraph breaks
/// (`"\n\n"` in `clean_text`). Trailing inline comments attached to code lines
/// are never merged with adjacent lines. Comments containing only whitespace
/// after stripping delimiters are omitted.
pub fn merge_comments(
    raw_comments: Vec<RawComment>,
    text: &str,
    line_index: &LineIndex,
) -> Vec<CommentBlock> {
    let mut blocks = Vec::new();
    let mut group: Vec<PendingLine> = Vec::new();

    for raw in raw_comments {
        match &raw.kind {
            CommentKind::Line { prefix } if raw.start_line == raw.end_line => {
                let prefix_owned = prefix.clone();
                let pending = build_pending_line(raw, &prefix_owned, text, line_index);
                let can_merge = match group.last() {
                    Some(prev) => {
                        prev.placement == LinePlacement::FullLine
                            && pending.placement == LinePlacement::FullLine
                            && pending.raw.start_line == prev.raw.end_line + 1
                            && pending.indent == prev.indent
                            && pending.prefix == prev.prefix
                    }
                    None => false,
                };
                if !can_merge && !group.is_empty() {
                    if let Some(block) = finalize_line_group(&group) {
                        blocks.push(block);
                    }
                    group.clear();
                }
                group.push(pending);
            }
            CommentKind::Line { prefix } => {
                if !group.is_empty() {
                    if let Some(block) = finalize_line_group(&group) {
                        blocks.push(block);
                    }
                    group.clear();
                }
                if let Some(block) = build_block_from_raw(&raw, prefix, text, line_index) {
                    blocks.push(block);
                }
            }
            CommentKind::Block { .. } => {
                if !group.is_empty() {
                    if let Some(block) = finalize_line_group(&group) {
                        blocks.push(block);
                    }
                    group.clear();
                }
                if let Some(block) = build_block_comment(&raw, text, line_index) {
                    blocks.push(block);
                }
            }
        }
    }

    if !group.is_empty()
        && let Some(block) = finalize_line_group(&group)
    {
        blocks.push(block);
    }

    blocks
}

fn build_pending_line(
    raw: RawComment,
    prefix: &str,
    text: &str,
    line_index: &LineIndex,
) -> PendingLine {
    let line_byte_range = line_index
        .line_byte_range(raw.start_line)
        .unwrap_or(raw.byte_range.start..raw.byte_range.end);
    let before = text
        .get(line_byte_range.start..raw.byte_range.start)
        .unwrap_or("");
    let placement = if before.chars().all(char::is_whitespace) {
        LinePlacement::FullLine
    } else {
        LinePlacement::TrailingInline
    };

    let (indent, block_byte_start, start_pos) = match placement {
        LinePlacement::FullLine => (
            before.to_owned(),
            line_byte_range.start,
            Position {
                line: raw.start_line,
                character: 0,
            },
        ),
        LinePlacement::TrailingInline => (
            String::new(),
            raw.byte_range.start,
            line_index.offset_to_position(raw.byte_range.start),
        ),
    };
    let end_pos = line_index.offset_to_position(raw.byte_range.end);
    let body = raw
        .text
        .strip_prefix(prefix)
        .unwrap_or(&raw.text)
        .trim()
        .to_owned();

    PendingLine {
        raw,
        indent,
        prefix: prefix.to_owned(),
        body,
        line_range: Range {
            start: start_pos,
            end: end_pos,
        },
        block_byte_start,
        placement,
    }
}

fn finalize_line_group(group: &[PendingLine]) -> Option<CommentBlock> {
    let first = group.first()?;
    let last = group.last()?;
    let clean_text = join_paragraphs(group.iter().map(|line| line.body.as_str()));
    if clean_text.trim().is_empty() {
        return None;
    }

    let original_lines = group
        .iter()
        .map(|line| CommentLineMeta {
            line: line.raw.start_line,
            indent: line.indent.clone(),
            prefix: line.prefix.clone(),
            range: line.line_range,
        })
        .collect();

    Some(CommentBlock {
        byte_range: first.block_byte_start..last.raw.byte_range.end,
        range: Range {
            start: first.line_range.start,
            end: last.line_range.end,
        },
        start_line: first.raw.start_line,
        end_line: last.raw.end_line,
        kind: CommentKind::Line {
            prefix: first.prefix.clone(),
        },
        indent: first.indent.clone(),
        clean_text,
        original_lines,
    })
}

fn build_block_from_raw(
    raw: &RawComment,
    prefix: &str,
    text: &str,
    line_index: &LineIndex,
) -> Option<CommentBlock> {
    let body = raw
        .text
        .lines()
        .map(|line| line.trim().strip_prefix(prefix).unwrap_or(line).trim())
        .collect::<Vec<_>>();
    let clean_text = join_paragraphs(body);
    if clean_text.trim().is_empty() {
        return None;
    }
    let line_byte_range = line_index
        .line_byte_range(raw.start_line)
        .unwrap_or(raw.byte_range.start..raw.byte_range.end);
    let before = text
        .get(line_byte_range.start..raw.byte_range.start)
        .unwrap_or("");
    let indent = if before.chars().all(char::is_whitespace) {
        before.to_owned()
    } else {
        String::new()
    };
    let start_byte = if indent.is_empty() {
        raw.byte_range.start
    } else {
        line_byte_range.start
    };
    let range = line_index.byte_range_to_range(start_byte..raw.byte_range.end);
    let original_lines = (raw.start_line..=raw.end_line)
        .filter_map(|line_no| {
            let lb = line_index.line_byte_range(line_no)?;
            let start_off = if line_no == raw.start_line {
                start_byte
            } else {
                lb.start
            };
            let end_off = if line_no == raw.end_line {
                raw.byte_range.end.min(lb.end)
            } else {
                lb.end
            };
            Some(CommentLineMeta {
                line: line_no,
                indent: indent.clone(),
                prefix: prefix.to_owned(),
                range: line_index.byte_range_to_range(start_off..end_off),
            })
        })
        .collect();

    Some(CommentBlock {
        byte_range: start_byte..raw.byte_range.end,
        range,
        start_line: raw.start_line,
        end_line: raw.end_line,
        kind: CommentKind::Line {
            prefix: prefix.to_owned(),
        },
        indent,
        clean_text,
        original_lines,
    })
}

fn build_block_comment(
    raw: &RawComment,
    text: &str,
    line_index: &LineIndex,
) -> Option<CommentBlock> {
    let CommentKind::Block { open, close } = &raw.kind else {
        return None;
    };

    let line_byte_range = line_index
        .line_byte_range(raw.start_line)
        .unwrap_or(raw.byte_range.start..raw.byte_range.end);
    let before = text
        .get(line_byte_range.start..raw.byte_range.start)
        .unwrap_or("");
    let is_full_line = before.chars().all(char::is_whitespace);
    let indent = if is_full_line {
        before.to_owned()
    } else {
        String::new()
    };
    let block_byte_start = if is_full_line {
        line_byte_range.start
    } else {
        raw.byte_range.start
    };

    let inner = raw
        .text
        .strip_prefix(open.as_str())
        .unwrap_or(&raw.text)
        .strip_suffix(close.as_str())
        .unwrap_or(&raw.text);

    let mut bodies = Vec::new();
    let mut line_prefixes = Vec::new();
    let split_lines: Vec<&str> = inner.split('\n').collect();
    let total = split_lines.len();

    for (idx, piece) in split_lines.into_iter().enumerate() {
        let piece = piece.strip_suffix('\r').unwrap_or(piece);
        let trimmed = piece.trim();
        if idx == 0 {
            line_prefixes.push(open.clone());
            if !trimmed.is_empty() {
                bodies.push(trimmed.to_owned());
            } else if total == 1 {
                bodies.push(String::new());
            }
        } else if idx + 1 == total && trimmed.is_empty() {
            line_prefixes.push(close.clone());
        } else if let Some(after_star) = trimmed.strip_prefix('*') {
            line_prefixes.push("*".to_owned());
            bodies.push(after_star.trim().to_owned());
        } else {
            line_prefixes.push(String::new());
            bodies.push(trimmed.to_owned());
        }
    }

    let clean_text = join_paragraphs(bodies.iter().map(String::as_str));
    if clean_text.trim().is_empty() {
        return None;
    }

    let mut original_lines = Vec::new();
    for line_no in raw.start_line..=raw.end_line {
        let idx = usize::try_from(line_no.saturating_sub(raw.start_line)).unwrap_or(0);
        let lb = line_index
            .line_byte_range(line_no)
            .unwrap_or(raw.byte_range.start..raw.byte_range.end);
        let start_off = if line_no == raw.start_line {
            block_byte_start
        } else {
            lb.start
        };
        let end_off = if line_no == raw.end_line {
            raw.byte_range.end.min(lb.end)
        } else {
            lb.end
        };
        let prefix = line_prefixes.get(idx).cloned().unwrap_or_default();
        original_lines.push(CommentLineMeta {
            line: line_no,
            indent: indent.clone(),
            prefix,
            range: line_index.byte_range_to_range(start_off..end_off),
        });
    }

    Some(CommentBlock {
        byte_range: block_byte_start..raw.byte_range.end,
        range: line_index.byte_range_to_range(block_byte_start..raw.byte_range.end),
        start_line: raw.start_line,
        end_line: raw.end_line,
        kind: CommentKind::Block {
            open: open.clone(),
            close: close.clone(),
        },
        indent,
        clean_text,
        original_lines,
    })
}

/// Join comment line bodies into paragraphs, collapsing intra-paragraph line breaks
/// into single spaces and keeping empty lines as `"\n\n"` paragraph breaks.
fn join_paragraphs<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(trimmed);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }

    paragraphs.join("\n\n")
}

/// Reconstruct a translated comment while preserving original indentation and comment markers.
pub fn format_comment_replacement(block: &CommentBlock, translated: &str) -> String {
    match &block.kind {
        CommentKind::Line { prefix } => {
            let mut out = String::new();
            let lines: Vec<&str> = translated.split('\n').collect();
            for (idx, raw_line) in lines.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if line.trim().is_empty() {
                    let _ = write!(out, "{}{prefix}", block.indent);
                } else {
                    let _ = write!(out, "{}{prefix} {line}", block.indent);
                }
            }
            out
        }
        CommentKind::Block { open, close } => {
            let lines: Vec<&str> = translated
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect();
            if lines.len() <= 1 && block.start_line == block.end_line {
                let single = lines.first().copied().unwrap_or("").trim();
                return format!("{}{open} {single} {close}", block.indent);
            }

            let uses_star_margin = block
                .original_lines
                .iter()
                .skip(1)
                .any(|meta| meta.prefix == "*");
            let mut out = String::new();
            let _ = writeln!(out, "{}{open}", block.indent);
            for line in lines {
                if line.trim().is_empty() {
                    if uses_star_margin {
                        let _ = writeln!(out, "{} *", block.indent);
                    } else {
                        out.push('\n');
                    }
                } else if uses_star_margin {
                    let _ = writeln!(out, "{} * {line}", block.indent);
                } else {
                    let _ = writeln!(out, "{} {line}", block.indent);
                }
            }
            if uses_star_margin {
                let _ = write!(out, "{} {close}", block.indent);
            } else {
                let _ = write!(out, "{}{close}", block.indent);
            }
            out
        }
    }
}

/// Classify a raw line-comment prefix (longest matching marker wins).
pub fn line_comment_prefix(raw: &str) -> String {
    for candidate in ["///", "//!", "//", "##", "#", "--", ";;", ";", "%%", "%"] {
        if raw.starts_with(candidate) {
            return candidate.to_owned();
        }
    }
    "//".to_owned()
}

/// Classify a raw block-comment opening and closing delimiter pair.
pub fn block_comment_delimiters(raw: &str) -> (String, String) {
    for (open, close) in [
        ("/**", "*/"),
        ("/*!", "*/"),
        ("/*", "*/"),
        ("<!--", "-->"),
        ("--[[", "]]"),
        ("{-", "-}"),
        ("#|", "|#"),
        ("(*", "*)"),
    ] {
        if raw.starts_with(open) {
            return (open.to_owned(), close.to_owned());
        }
    }
    ("/*".to_owned(), "*/".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_line(text: &str, line_index: &LineIndex, line: u32, start_col: usize) -> RawComment {
        let lb = line_index.line_byte_range(line).unwrap();
        let start = lb.start + start_col;
        let line_str = &text[start..lb.end];
        let prefix = line_comment_prefix(line_str);
        RawComment {
            byte_range: start..lb.end,
            start_line: line,
            end_line: line,
            kind: CommentKind::Line { prefix },
            text: line_str.to_owned(),
        }
    }

    #[test]
    fn merges_adjacent_line_comments_with_blank_paragraph_break() {
        let src =
            "    // First sentence\n    // continues here.\n    //\n    // Second paragraph.\n";
        let idx = LineIndex::new(src);
        let raw = vec![
            raw_line(src, &idx, 0, 4),
            raw_line(src, &idx, 1, 4),
            raw_line(src, &idx, 2, 4),
            raw_line(src, &idx, 3, 4),
        ];

        let blocks = merge_comments(raw, src, &idx);
        assert_eq!(blocks.len(), 1, "should merge into one block");
        let block = &blocks[0];
        assert_eq!(block.original_lines.len(), 4, "4 original lines preserved");
        assert_eq!(
            block.clean_text, "First sentence continues here.\n\nSecond paragraph.",
            "paragraph break preserved"
        );
        assert_eq!(block.indent, "    ", "indent preserved");
        assert_eq!(
            format_comment_replacement(block, "第一句\n\n第二段"),
            "    // 第一句\n    //\n    // 第二段",
            "write-back preserves indent and prefix"
        );
    }

    #[test]
    fn splits_different_prefixes_and_indents() {
        let src = "/// Doc line 1\n/// Doc line 2\n// Normal comment\n  // Indented comment\n";
        let idx = LineIndex::new(src);
        let raw = vec![
            raw_line(src, &idx, 0, 0),
            raw_line(src, &idx, 1, 0),
            raw_line(src, &idx, 2, 0),
            raw_line(src, &idx, 3, 2),
        ];

        let blocks = merge_comments(raw, src, &idx);
        assert_eq!(blocks.len(), 3, "should split into 3 distinct blocks");
        assert_eq!(
            blocks[0].kind,
            CommentKind::Line {
                prefix: "///".to_owned()
            },
            "doc comment prefix kept"
        );
        assert_eq!(
            format_comment_replacement(&blocks[0], "文档第一行\n文档第二行"),
            "/// 文档第一行\n/// 文档第二行",
            "doc comment prefix preserved on write-back"
        );
    }

    #[test]
    fn does_not_merge_trailing_inline_comments() {
        let src = "let a = 1; // alpha\nlet b = 2; // beta\n";
        let idx = LineIndex::new(src);
        let raw = vec![raw_line(src, &idx, 0, 11), raw_line(src, &idx, 1, 11)];

        let blocks = merge_comments(raw, src, &idx);
        assert_eq!(blocks.len(), 2, "trailing inline comments stay separate");
        assert_eq!(
            format_comment_replacement(&blocks[0], "甲"),
            "// 甲",
            "trailing comment replacement has no leading indent"
        );
        assert_eq!(
            idx.slice_range(src, blocks[0].range),
            Ok("// alpha"),
            "trailing comment range excludes code"
        );
    }

    #[test]
    fn formats_single_and_multi_line_block_comments() {
        let single_src = "  /* Hello world */";
        let single_idx = LineIndex::new(single_src);
        let single_raw = vec![RawComment {
            byte_range: 2..single_src.len(),
            start_line: 0,
            end_line: 0,
            kind: CommentKind::Block {
                open: "/*".to_owned(),
                close: "*/".to_owned(),
            },
            text: "/* Hello world */".to_owned(),
        }];
        let single_blocks = merge_comments(single_raw, single_src, &single_idx);
        assert_eq!(
            format_comment_replacement(&single_blocks[0], "你好世界"),
            "  /* 你好世界 */",
            "single-line block formatting"
        );

        let multi_src = "  /**\n   * First line\n   * second line\n   */";
        let multi_idx = LineIndex::new(multi_src);
        let multi_raw = vec![RawComment {
            byte_range: 2..multi_src.len(),
            start_line: 0,
            end_line: 3,
            kind: CommentKind::Block {
                open: "/**".to_owned(),
                close: "*/".to_owned(),
            },
            text: multi_src[2..].to_owned(),
        }];
        let multi_blocks = merge_comments(multi_raw, multi_src, &multi_idx);
        assert_eq!(
            multi_blocks[0].clean_text, "First line second line",
            "jsdoc star margins stripped"
        );
        assert_eq!(
            format_comment_replacement(&multi_blocks[0], "第一行\n第二行"),
            "  /**\n   * 第一行\n   * 第二行\n   */",
            "jsdoc star margins preserved"
        );
    }
}
