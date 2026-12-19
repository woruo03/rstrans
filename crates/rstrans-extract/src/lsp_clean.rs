//! Cleaner that strips code blocks and signature headers from LSP hover Markdown.

use std::sync::LazyLock;

use regex::Regex;

static SIGNATURE_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?(?:extern\s+\S+\s+)?",
        r"(?:fn|struct|enum|trait|impl|type|mod|let|static|function|class|interface|namespace|var|func|def|package)\s+",
        r"|\((?:method|property|parameter|local var|function|alias|enum member|getter|setter|type parameter)\)\s+",
    ))
    .expect("valid")
});

/// Extract only natural-language prose segments from an LSP hover Markdown payload.
///
/// Removes fenced code blocks (```` ```...``` ```` / `~~~...~~~`), indented code
/// blocks (4+ spaces or tab after a blank line), horizontal rules (`---`, `***`,
/// `___`), and standalone code signature lines.
pub fn extract_lsp_prose_segments(markdown: &str) -> Vec<String> {
    let mut segments: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();

    let mut active_fence: Option<(char, usize)> = None;
    let mut prev_blank = true;
    let mut in_indented_code = false;

    for raw_line in markdown.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();

        if let Some((fence_char, fence_len)) = active_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                active_fence = None;
                prev_blank = true;
            }
            continue;
        }

        if let Some((fence_char, fence_len)) = opening_fence(trimmed) {
            flush_segment(&mut current, &mut segments);
            active_fence = Some((fence_char, fence_len));
            prev_blank = false;
            in_indented_code = false;
            continue;
        }

        if trimmed.is_empty() {
            flush_segment(&mut current, &mut segments);
            prev_blank = true;
            in_indented_code = false;
            continue;
        }

        if is_indented_code_line(line) && (prev_blank || in_indented_code) {
            flush_segment(&mut current, &mut segments);
            in_indented_code = true;
            prev_blank = false;
            continue;
        }
        in_indented_code = false;

        if is_horizontal_rule(trimmed) || is_standalone_signature(trimmed) {
            flush_segment(&mut current, &mut segments);
            prev_blank = false;
            continue;
        }

        current.push(trimmed.to_owned());
        prev_blank = false;
    }

    flush_segment(&mut current, &mut segments);
    segments
}

/// Strip code blocks, horizontal rules, and standalone signatures from LSP hover Markdown,
/// returning clean prose joined with blank lines.
pub fn clean_lsp_markdown(markdown: &str) -> String {
    extract_lsp_prose_segments(markdown).join("\n\n")
}

fn flush_segment(current: &mut Vec<String>, segments: &mut Vec<String>) {
    if !current.is_empty() {
        segments.push(current.join("\n"));
        current.clear();
    }
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn is_closing_fence(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count * fence_char.len_utf8()..].trim().is_empty()
}

fn is_indented_code_line(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(marker) = chars.next() else {
        return false;
    };
    if !matches!(marker, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1_usize;
    for ch in chars {
        if ch != marker {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_standalone_signature(trimmed: &str) -> bool {
    if trimmed.starts_with('#') {
        return false;
    }
    SIGNATURE_PREFIX_RE.is_match(trimmed) && !looks_like_sentence(trimmed)
}

fn looks_like_sentence(text: &str) -> bool {
    let word_count = text.split_whitespace().count();
    word_count >= 5 && text.ends_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_rust_analyzer_hover_code_and_keeps_prose() {
        let md = "\
```rust
alloc::vec::Vec
pub fn push(&mut self, value: T)
```

---

Appends an element to the back of a collection.

# Panics

Panics if the new capacity exceeds `isize::MAX` bytes.";

        let cleaned = clean_lsp_markdown(md);
        assert!(
            !cleaned.contains("pub fn push"),
            "code fence stripped: {cleaned}"
        );
        assert!(
            !cleaned.contains("---"),
            "horizontal rule stripped: {cleaned}"
        );
        assert!(
            cleaned.contains("Appends an element to the back of a collection."),
            "prose kept: {cleaned}"
        );
        assert!(cleaned.contains("# Panics"), "doc heading kept: {cleaned}");
        assert!(
            cleaned.contains("Panics if the new capacity exceeds `isize::MAX` bytes."),
            "panics prose kept: {cleaned}"
        );
    }

    #[test]
    fn strips_typescript_hover_signature_and_indented_code() {
        let md = "\
```typescript
(method) Array<number>.push(...items: number[]): number
```
---
Appends new elements to the end of an array.

    const n = [1, 2].push(3);

Returns the new length of the array.";

        let segments = extract_lsp_prose_segments(md);
        assert_eq!(
            segments,
            vec![
                "Appends new elements to the end of an array.",
                "Returns the new length of the array.",
            ],
            "only prose segments returned"
        );
    }

    #[test]
    fn strips_standalone_signature_header() {
        let md = "(method) Logger.info(msg: string): void\n\nLogs an informational message.";
        let cleaned = clean_lsp_markdown(md);
        assert_eq!(
            cleaned, "Logs an informational message.",
            "standalone signature header stripped"
        );
    }
}
