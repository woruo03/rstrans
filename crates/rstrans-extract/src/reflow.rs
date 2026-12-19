//! CJK-aware visual reflow aligned strictly to original source comment lines.

use rstrans_protocol::types::RenderedCommentLine;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::merge::{CommentBlock, CommentLineRole};

const ELLIPSIS: char = '…';

/// Reflow translated comment prose to fit `block.original_lines.len()` lines
/// within `max_line_width` display columns (CJK = width 2, ASCII = width 1).
///
/// The returned vector always has the exact same length and line numbers as
/// `block.original_lines`. If the wrapped text exceeds the available line count,
/// remaining content is folded onto the final line and truncated with a trailing
/// `…` ellipsis if it exceeds `max_line_width`.
pub fn reflow_translation(
    block: &CommentBlock,
    translated: &str,
    max_line_width: usize,
) -> Vec<RenderedCommentLine> {
    let target_count = block.original_lines.len();
    if target_count == 0 {
        return Vec::new();
    }
    let width = max_line_width.max(1);

    let paragraphs = split_paragraphs(translated);
    let mut wrapped: Vec<String> = Vec::new();
    for (p_idx, paragraph) in paragraphs.iter().enumerate() {
        if p_idx > 0 {
            wrapped.push(String::new());
        }
        wrapped.extend(wrap_paragraph(paragraph, width));
    }

    let content_indices: Vec<usize> = block
        .original_lines
        .iter()
        .enumerate()
        .filter_map(|(idx, meta)| (meta.role == CommentLineRole::Content).then_some(idx))
        .collect();

    let fitted = if !content_indices.is_empty() && content_indices.len() < target_count {
        let content_fitted = fit_into_line_count(wrapped, content_indices.len(), width);
        let mut aligned = vec![String::new(); target_count];
        for (line_idx, text) in content_indices.into_iter().zip(content_fitted) {
            aligned[line_idx] = text;
        }
        aligned
    } else {
        fit_into_line_count(wrapped, target_count, width)
    };

    block
        .original_lines
        .iter()
        .zip(fitted)
        .map(|(meta, text)| RenderedCommentLine {
            line: meta.line,
            original_range: meta.range,
            text,
        })
        .collect()
}

fn split_paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
        } else {
            if !current.is_empty() && needs_space_between(&current, line) {
                current.push(' ');
            }
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }

    paragraphs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Space,
    Word,
    WideChar,
}

fn tokenize(text: &str) -> Vec<(TokenKind, &str)> {
    let mut tokens = Vec::new();
    let mut iter = text.char_indices().peekable();

    while let Some((start, ch)) = iter.next() {
        if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if next_ch.is_whitespace() {
                    end = next_idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push((TokenKind::Space, &text[start..end]));
        } else if ch.width().unwrap_or(0) >= 2 {
            tokens.push((TokenKind::WideChar, &text[start..start + ch.len_utf8()]));
        } else {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if !next_ch.is_whitespace() && next_ch.width().unwrap_or(0) < 2 {
                    end = next_idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push((TokenKind::Word, &text[start..end]));
        }
    }

    tokens
}

fn wrap_paragraph(paragraph: &str, max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0_usize;
    let mut pending_space = false;

    for (kind, token) in tokenize(paragraph) {
        match kind {
            TokenKind::Space => {
                if !current.is_empty() {
                    pending_space = true;
                }
            }
            TokenKind::WideChar => {
                let tok_w = token.width();
                let space_w = usize::from(pending_space && needs_space_with_next(&current, token));
                if !current.is_empty() && current_width + space_w + tok_w > max_width {
                    lines.push(std::mem::take(&mut current));
                    current_width = 0;
                    pending_space = false;
                } else if space_w == 1 {
                    current.push(' ');
                    current_width += 1;
                    pending_space = false;
                } else {
                    pending_space = false;
                }
                current.push_str(token);
                current_width += tok_w;
            }
            TokenKind::Word => {
                let tok_w = token.width();
                let space_w = usize::from(pending_space && !current.is_empty());
                if !current.is_empty() && current_width + space_w + tok_w <= max_width {
                    if space_w == 1 {
                        current.push(' ');
                        current_width += 1;
                    }
                    current.push_str(token);
                    current_width += tok_w;
                    pending_space = false;
                } else if tok_w <= max_width {
                    if !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                    }
                    current.push_str(token);
                    current_width = tok_w;
                    pending_space = false;
                } else {
                    // Single word exceeds max_width: split by char so no content is lost.
                    if !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    pending_space = false;
                    for ch in token.chars() {
                        let cw = ch.width().unwrap_or(0);
                        if !current.is_empty() && current_width + cw > max_width {
                            lines.push(std::mem::take(&mut current));
                            current_width = 0;
                        }
                        current.push(ch);
                        current_width += cw;
                    }
                }
            }
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }

    lines
}

fn fit_into_line_count(
    mut wrapped: Vec<String>,
    target_count: usize,
    max_width: usize,
) -> Vec<String> {
    if wrapped.len() <= target_count {
        wrapped.resize(target_count, String::new());
        return wrapped;
    }

    let mut result: Vec<String> = wrapped.drain(..target_count - 1).collect();
    let mut tail = String::new();
    for piece in wrapped {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !tail.is_empty() && needs_space_between(&tail, trimmed) {
            tail.push(' ');
        }
        tail.push_str(trimmed);
    }
    result.push(truncate_with_ellipsis(&tail, max_width));
    result
}

fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    let ellipsis_w = ELLIPSIS.width().unwrap_or(1);
    let budget = max_width.saturating_sub(ellipsis_w);
    let mut out = String::new();
    let mut used = 0_usize;

    for ch in text.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    let trimmed = out.trim_end();
    let mut final_str = trimmed.to_owned();
    final_str.push(ELLIPSIS);
    final_str
}

fn needs_space_between(left: &str, right: &str) -> bool {
    let Some(last_ch) = left.chars().last() else {
        return false;
    };
    let Some(first_ch) = right.chars().next() else {
        return false;
    };
    last_ch.width().unwrap_or(0) < 2 && first_ch.width().unwrap_or(0) < 2
}

fn needs_space_with_next(left: &str, right: &str) -> bool {
    needs_space_between(left, right)
}

#[cfg(test)]
mod tests {
    use rstrans_protocol::types::{Position, Range};

    use super::*;
    use crate::merge::{CommentKind, CommentLineMeta};

    fn sample_block(line_count: u32) -> CommentBlock {
        let lines = (0..line_count)
            .map(|line| CommentLineMeta {
                line,
                indent: String::new(),
                prefix: "//".to_owned(),
                range: Range {
                    start: Position { line, character: 0 },
                    end: Position {
                        line,
                        character: 20,
                    },
                },
                role: CommentLineRole::Content,
            })
            .collect();
        CommentBlock {
            byte_range: 0..20,
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: line_count.saturating_sub(1),
                    character: 20,
                },
            },
            start_line: 0,
            end_line: line_count.saturating_sub(1),
            kind: CommentKind::Line {
                prefix: "//".to_owned(),
            },
            indent: String::new(),
            clean_text: String::new(),
            original_lines: lines,
        }
    }

    #[test]
    fn wraps_cjk_by_display_width_two() {
        let block = sample_block(3);
        let rendered = reflow_translation(&block, "你好世界测试换行", 8);
        assert_eq!(rendered.len(), 3, "line count matches original block");
        assert_eq!(rendered[0].text, "你好世界", "4 CJK chars = 8 columns");
        assert_eq!(rendered[1].text, "测试换行", "next 4 CJK chars = 8 columns");
        assert_eq!(rendered[2].text, "", "unused line padded empty");
    }

    #[test]
    fn wraps_ascii_without_splitting_words() {
        let block = sample_block(3);
        let rendered = reflow_translation(&block, "alpha beta gamma delta", 11);
        assert_eq!(rendered[0].text, "alpha beta", "10 cols fits");
        assert_eq!(rendered[1].text, "gamma delta", "11 cols fits");
        assert_eq!(rendered[2].text, "", "unused trailing slot");
    }

    #[test]
    fn folds_overflow_with_ellipsis() {
        let block = sample_block(2);
        let rendered = reflow_translation(&block, "one two three four five six", 8);
        assert_eq!(rendered.len(), 2, "strictly preserves 2 lines");
        assert_eq!(rendered[0].text, "one two", "first line normal");
        assert!(
            rendered[1].text.ends_with('…'),
            "overflow line ends with ellipsis: {:?}",
            rendered[1].text
        );
        assert!(
            rendered[1].text.width() <= 8,
            "overflow line respects max_line_width"
        );
    }

    #[test]
    fn preserves_paragraph_blank_line() {
        let block = sample_block(3);
        let rendered = reflow_translation(&block, "第一段\n\n第二段", 20);
        assert_eq!(rendered[0].text, "第一段", "first paragraph");
        assert_eq!(rendered[1].text, "", "blank paragraph separator");
        assert_eq!(rendered[2].text, "第二段", "second paragraph");
    }

    #[test]
    fn skips_delimiter_only_lines_in_multiline_block_comment() {
        let src = "/**\n * Hello world\n */";
        let idx = crate::line_index::LineIndex::new(src);
        let raw = vec![crate::merge::RawComment {
            byte_range: 0..src.len(),
            start_line: 0,
            end_line: 2,
            kind: CommentKind::Block {
                open: "/**".to_owned(),
                close: "*/".to_owned(),
            },
            text: src.to_owned(),
        }];
        let blocks = crate::merge::merge_comments(raw, src, &idx);
        let rendered = reflow_translation(&blocks[0], "你好世界", 20);
        assert_eq!(rendered.len(), 3, "preserves 3 original lines");
        assert_eq!(rendered[0].text, "", "opening delimiter line stays empty");
        assert_eq!(rendered[1].text, "你好世界", "content placed on line 1");
        assert_eq!(rendered[2].text, "", "closing delimiter line stays empty");
    }
}
