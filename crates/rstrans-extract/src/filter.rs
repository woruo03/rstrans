//! Trivial string literal filtering and quote stripping.

use std::sync::LazyLock;

use regex::Regex;

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:https?|ftp|wss?|mailto|file|data):\S+$").expect("valid"));

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
        .expect("valid")
});

static HEX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:#|0x)[0-9a-f]+$|^[0-9a-f]{8,}$").expect("valid"));

static PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Za-z]:\\|\.{1,2}[\\/]|~[\\/]|/)\S*$").expect("valid"));

static IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.:/\-]*$").expect("valid"));

/// Strip outer string literal delimiters (quotes, backticks, triple quotes, and
/// language prefixes such as Rust `r#"..."#` or Python `f"""..."""`).
pub fn strip_string_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "";
    }

    // Rust raw strings: r"...", r#"..."#, br#"..."#
    if let Some(rest) = trimmed
        .strip_prefix("br")
        .or_else(|| trimmed.strip_prefix('r'))
    {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let after_hashes = &rest[hashes..];
        if let Some(inner) = after_hashes.strip_prefix('"') {
            let suffix = &rest[..hashes];
            if let Some(without_quote) = inner.strip_suffix(suffix)
                && let Some(content) = without_quote.strip_suffix('"')
            {
                return content;
            }
        }
    }

    // Python/Rust short literal prefixes before quotes (b, f, u, rb, fr, etc.)
    let candidate = strip_literal_prefix(trimmed);

    for delim in ["\"\"\"", "'''", "\"", "'", "`"] {
        if candidate.len() >= delim.len() * 2
            && let Some(rest) = candidate.strip_prefix(delim)
            && let Some(inner) = rest.strip_suffix(delim)
        {
            return inner;
        }
    }

    trimmed
}

/// Format a translated string back into its original literal delimiter style,
/// escaping internal quotes, backslashes, and newlines as needed.
pub fn format_string_replacement(raw_text: &str, translated: &str) -> String {
    let lead_len = raw_text.len().saturating_sub(raw_text.trim_start().len());
    let trail_len = raw_text.len().saturating_sub(raw_text.trim_end().len());
    let leading = &raw_text[..lead_len];
    let trailing = &raw_text[raw_text.len().saturating_sub(trail_len)..];
    let trimmed = raw_text.trim();

    let formatted = if let Some(raw_replaced) = format_rust_raw_string(trimmed, translated) {
        raw_replaced
    } else if let Some(delim_replaced) = format_delimited_string(trimmed, translated) {
        delim_replaced
    } else {
        translated.to_owned()
    };

    let mut out = String::with_capacity(leading.len() + formatted.len() + trailing.len());
    out.push_str(leading);
    out.push_str(&formatted);
    out.push_str(trailing);
    out
}

fn format_rust_raw_string(trimmed: &str, translated: &str) -> Option<String> {
    let (prefix_tag, rest) = if let Some(after) = trimmed.strip_prefix("br") {
        ("br", after)
    } else {
        let after = trimmed.strip_prefix('r')?;
        ("r", after)
    };
    let mut hashes = rest.bytes().take_while(|&b| b == b'#').count();
    let after_hashes = &rest[hashes..];
    let inner = after_hashes.strip_prefix('"')?;
    let suffix = &rest[..hashes];
    let without_suffix = inner.strip_suffix(suffix)?;
    let _content = without_suffix.strip_suffix('"')?;

    while translated.contains(&format!("\"{}", "#".repeat(hashes))) {
        hashes += 1;
    }
    let fence = "#".repeat(hashes);
    Some(format!("{prefix_tag}{fence}\"{translated}\"{fence}"))
}

fn format_delimited_string(trimmed: &str, translated: &str) -> Option<String> {
    let prefix_len = trimmed
        .bytes()
        .take(2)
        .take_while(|b| matches!(b, b'b' | b'B' | b'f' | b'F' | b'r' | b'R' | b'u' | b'U'))
        .count();
    let prefix = &trimmed[..prefix_len];
    let candidate = &trimmed[prefix_len..];
    let is_raw = prefix.bytes().any(|b| matches!(b, b'r' | b'R'));

    for delim in ["\"\"\"", "'''"] {
        if candidate.len() >= delim.len() * 2
            && candidate.starts_with(delim)
            && candidate.ends_with(delim)
        {
            let quote = delim.chars().next()?;
            let escaped = if is_raw && !translated.contains(delim) && !translated.ends_with(quote) {
                translated.to_owned()
            } else {
                escape_triple_quoted(translated, delim, quote)
            };
            return Some(format!("{prefix}{delim}{escaped}{delim}"));
        }
    }

    for delim in ["\"", "'", "`"] {
        if candidate.len() >= delim.len() * 2
            && candidate.starts_with(delim)
            && candidate.ends_with(delim)
        {
            let quote = delim.chars().next()?;
            let newline_mode = if quote == '`' {
                StringNewlineMode::Preserve
            } else {
                StringNewlineMode::Escape
            };
            let escaped = if is_raw
                && !translated.contains(quote)
                && (newline_mode == StringNewlineMode::Preserve || !translated.contains('\n'))
            {
                translated.to_owned()
            } else {
                escape_single_delimited(translated, quote, newline_mode)
            };
            return Some(format!("{prefix}{delim}{escaped}{delim}"));
        }
    }

    None
}

fn escape_triple_quoted(text: &str, delim: &str, quote: char) -> String {
    let mut out = text.replace('\\', "\\\\");
    let escaped_delim: String = delim.chars().flat_map(|c| ['\\', c]).collect();
    out = out.replace(delim, &escaped_delim);
    if out.ends_with(quote) {
        let len = out.len();
        let before = &out[..len - quote.len_utf8()];
        let trailing_slashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
        if trailing_slashes % 2 == 0 {
            out.insert(len - quote.len_utf8(), '\\');
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringNewlineMode {
    Preserve,
    Escape,
}

fn escape_single_delimited(text: &str, quote: char, newline_mode: StringNewlineMode) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            '\n' if newline_mode == StringNewlineMode::Escape => out.push_str("\\n"),
            '\r' if newline_mode == StringNewlineMode::Escape => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn strip_literal_prefix(s: &str) -> &str {
    let prefix_len = s
        .bytes()
        .take(2)
        .take_while(|b| matches!(b, b'b' | b'B' | b'f' | b'F' | b'r' | b'R' | b'u' | b'U'))
        .count();
    let after = &s[prefix_len..];
    if after.starts_with('"') || after.starts_with('\'') || after.starts_with('`') {
        after
    } else {
        s
    }
}

/// Return `true` if a string literal contains natural-language text worth translating.
///
/// Rejects empty strings, strings with fewer than two alphabetic/CJK characters,
/// URLs, file paths, hex literals, UUIDs, pure numbers/symbols, and single
/// identifiers without spaces or CJK prose.
pub fn is_meaningful_string(text: &str) -> bool {
    let content = strip_string_quotes(text).trim();
    if content.is_empty() {
        return false;
    }

    let mut alpha_or_cjk = 0_usize;
    let mut has_whitespace = false;
    let mut has_cjk = false;

    for ch in content.chars() {
        if ch.is_whitespace() {
            has_whitespace = true;
        }
        if is_cjk(ch) {
            has_cjk = true;
            alpha_or_cjk += 1;
        } else if ch.is_alphabetic() {
            alpha_or_cjk += 1;
        }
    }

    if alpha_or_cjk < 2 {
        return false;
    }

    if has_cjk {
        return true;
    }

    if !has_whitespace {
        if URL_RE.is_match(content)
            || UUID_RE.is_match(content)
            || HEX_RE.is_match(content)
            || PATH_RE.is_match(content)
            || IDENT_RE.is_match(content)
        {
            return false;
        }
        // Single tokens containing multiple path separators are treated as paths.
        let slashes = content.chars().filter(|&c| c == '/' || c == '\\').count();
        if slashes >= 2 {
            return false;
        }
    }

    true
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}' // Hiragana & Katakana
        | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
        | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
        | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
        | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_trivial_literals() {
        let rejected = [
            "",
            "\"\"",
            "\"a\"",
            "\"12345\"",
            "\"!@#$%\"",
            "\"https://example.com/api/v1\"",
            "\"http://localhost:8080/foo\"",
            "\"/usr/local/bin/rstrans\"",
            "\"./src/main.rs\"",
            "\"../config.toml\"",
            "\"C:\\Users\\demo\\file.txt\"",
            "\"550e8400-e29b-41d4-a716-446655440000\"",
            "\"deadbeefcafe\"",
            "\"0xDEADBEEF\"",
            "\"#ff00aa\"",
            "\"foo_bar\"",
            "\"camelCaseId\"",
            "\"SCREAMING_CONST\"",
            "\"kebab-case-key\"",
            "\"module::symbol\"",
            "r#\"plain_ident\"#",
            "\"\"\"https://example.org\"\"\"",
            "'./relative/path'",
            "`some.config.key`",
        ];

        for sample in rejected {
            assert!(
                !is_meaningful_string(sample),
                "expected {sample:?} to be filtered out"
            );
        }
    }

    #[test]
    fn keeps_natural_language_prose() {
        let accepted = [
            "\"Failed to connect to database\"",
            "\"Hello, world!\"",
            "r#\"Please restart the editor to apply changes.\"#",
            "\"\"\"Compute the rolling average over a window.\"\"\"",
            "\"用户登录成功\"",
            "\"你好\"",
            "\"Read/write access denied\"",
            "\"Connection timed out after 30 seconds.\"",
        ];

        for sample in accepted {
            assert!(
                is_meaningful_string(sample),
                "expected {sample:?} to be kept"
            );
        }
    }

    #[test]
    fn strips_various_quote_forms() {
        assert_eq!(strip_string_quotes("\"hello\""), "hello", "double quotes");
        assert_eq!(strip_string_quotes("'hello'"), "hello", "single quotes");
        assert_eq!(strip_string_quotes("`hello`"), "hello", "backticks");
        assert_eq!(
            strip_string_quotes("r#\"hello \"world\"\"#"),
            "hello \"world\"",
            "rust raw string"
        );
        assert_eq!(
            strip_string_quotes("f\"\"\"doc text\"\"\""),
            "doc text",
            "python f-string triple quotes"
        );
    }

    #[test]
    fn formats_string_replacements_preserving_delimiters_and_escaping() {
        assert_eq!(
            format_string_replacement(r#""Say \"hi\"""#, "Say \"yo\"\nnow"),
            r#""Say \"yo\"\nnow""#,
            "double-quoted string escapes quotes and newlines"
        );
        assert_eq!(
            format_string_replacement(r"'it\'s ok'", "it's fine"),
            r"'it\'s fine'",
            "single-quoted string escapes apostrophe"
        );
        assert_eq!(
            format_string_replacement("r#\"raw \"text\"\"#", "new \"# text"),
            "r##\"new \"# text\"##",
            "rust raw string bumps hash fence on collision"
        );
        assert_eq!(
            format_string_replacement("\"\"\"hello\"\"\"", "world\"\"\""),
            "\"\"\"world\\\"\\\"\\\"\"\"\"",
            "triple-quoted string escapes colliding triple quote"
        );
        assert_eq!(
            format_string_replacement("\"\"\"a\"\"\"", "end\\\""),
            "\"\"\"end\\\\\\\"\"\"\"",
            "triple-quoted string escapes trailing quote after escaped backslash"
        );
    }
}
