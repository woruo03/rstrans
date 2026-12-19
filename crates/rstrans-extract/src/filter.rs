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
}
