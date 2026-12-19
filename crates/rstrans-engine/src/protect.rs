//! Placeholder, code, URL, format-specifier, and glossary term protection.
//!
//! Uses a segment-based masking pipeline so earlier rules (fenced code, inline code, URLs)
//! are never double-masked by later rules (format specifiers, glossary terms).

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::glossary::{Glossary, find_term_span};

static RE_FENCED_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?```").expect("valid fenced code regex"));
static RE_INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`\n]+`").expect("valid inline code regex"));
static RE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>"'\]]+"#).expect("valid URL regex"));
static RE_DOLLAR_BRACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{[A-Za-z_][A-Za-z0-9_.\-]*\}").expect("valid dollar-brace regex")
});
static RE_BRACE_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[A-Za-z0-9_.:,\-]*\}").expect("valid brace placeholder regex"));
// Exclude ' ' from printf flags so English prose like "Save 50% of time" or "100% done"
// is never misclassified as a format specifier.
static RE_PRINTF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"%(?:\d+\$)?[+\-#0]*(?:\d+|\*)?(?:\.(?:\d+|\*))?[sdifuxXoeEgGvVp%]")
        .expect("valid printf regex")
});
static RE_NOTRANSLATE_SPAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<span\b[^>]*\bclass\s*=\s*["']notranslate["'][^>]*>(.*?)</span>"#)
        .expect("valid notranslate span regex")
});
static RE_BR_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").expect("valid br tag regex"));

/// Wire format used to shield protected spans during translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtectionStyle {
    /// HTML `<span class="notranslate" translate="no">...</span>` wrappers (for `google2`, `bing`).
    HtmlSpan,
    /// Opaque `__RST{n}__` placeholder tokens (for `google`, `openaiCompatible`).
    OpaqueToken,
}

/// Single masked span recorded during [`protect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// Placeholder token embedded in the masked text (for `OpaqueToken` mode).
    pub token: String,
    /// Original source substring that was masked.
    pub original: String,
    /// Final string expected after restoration (`original` for DNT/code, target term for glossary overrides).
    pub replacement: String,
}

/// Masked text paired with the metadata required to restore it after translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedText {
    /// Text safe to send to a translation provider.
    pub masked: String,
    /// Style used to produce `masked`.
    pub style: ProtectionStyle,
    /// Ordered placeholders inserted into `masked`.
    pub placeholders: Vec<Placeholder>,
}

/// Outcome of restoring protected spans inside translated output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreResult {
    /// Restored text with protected spans and glossary replacements applied.
    pub text: String,
    /// Placeholders whose tokens or expected values could not be found in the translation.
    pub missing_tokens: Vec<String>,
}

enum Segment<'a> {
    Plain(&'a str),
    Protected(usize),
}

#[derive(Clone, Copy)]
enum TermMode<'a> {
    Override(&'a str),
    PreserveMatched,
}

/// Mask code blocks, inline code, URLs, format placeholders, and glossary terms in `text`.
pub fn protect(text: &str, style: ProtectionStyle, glossary: &Glossary) -> ProtectedText {
    let mut segments = vec![Segment::Plain(text)];
    let mut placeholders: Vec<Placeholder> = Vec::new();
    let token_prefix = unique_token_prefix(text, glossary);

    // 1. Fenced code blocks
    apply_regex_rule(
        &mut segments,
        &mut placeholders,
        &RE_FENCED_CODE,
        &token_prefix,
    );
    // 2. Inline code spans
    apply_regex_rule(
        &mut segments,
        &mut placeholders,
        &RE_INLINE_CODE,
        &token_prefix,
    );
    // 3. URLs (trim trailing prose punctuation and preserve balanced parentheses)
    apply_url_rule(&mut segments, &mut placeholders, &token_prefix);
    // 4. Format placeholders (${var}, {0}/{name}/{}, %s/%d/%f/...)
    apply_regex_rule(
        &mut segments,
        &mut placeholders,
        &RE_DOLLAR_BRACE,
        &token_prefix,
    );
    apply_regex_rule(
        &mut segments,
        &mut placeholders,
        &RE_BRACE_PLACEHOLDER,
        &token_prefix,
    );
    apply_printf_rule(&mut segments, &mut placeholders, &token_prefix);

    // 5. Explicit glossary terms (source -> target replacement)
    if glossary.is_enabled() {
        if let Some(re) = glossary.terms_regex() {
            apply_term_regex_rule(
                &mut segments,
                &mut placeholders,
                re,
                glossary,
                &token_prefix,
            );
        } else {
            for (src, dst) in glossary.terms() {
                apply_term_rule(
                    &mut segments,
                    &mut placeholders,
                    src,
                    TermMode::Override(dst),
                    &token_prefix,
                );
            }
        }
        // 6. Do-not-translate terms (preserve matched source casing)
        if let Some(re) = glossary.dnt_regex() {
            apply_regex_rule(&mut segments, &mut placeholders, re, &token_prefix);
        } else {
            for term in glossary.do_not_translate() {
                apply_term_rule(
                    &mut segments,
                    &mut placeholders,
                    term,
                    TermMode::PreserveMatched,
                    &token_prefix,
                );
            }
        }
    }

    let mut masked = String::with_capacity(text.len() + placeholders.len() * 24);
    for seg in segments {
        match seg {
            Segment::Plain(s) => match style {
                ProtectionStyle::HtmlSpan => masked.push_str(&encode_html_fragment(s)),
                ProtectionStyle::OpaqueToken => masked.push_str(s),
            },
            Segment::Protected(idx) => {
                let ph = &placeholders[idx];
                match style {
                    ProtectionStyle::HtmlSpan => {
                        let escaped = encode_html_fragment(&ph.replacement);
                        masked.push_str(r#"<span class="notranslate" translate="no">"#);
                        masked.push_str(&escaped);
                        masked.push_str("</span>");
                    }
                    ProtectionStyle::OpaqueToken => masked.push_str(&ph.token),
                }
            }
        }
    }

    ProtectedText {
        masked,
        style,
        placeholders,
    }
}

/// Restore masked placeholders and verify whether every protected span survived translation.
pub fn restore(protected: &ProtectedText, translated: &str) -> RestoreResult {
    if protected.style == ProtectionStyle::OpaqueToken && protected.placeholders.is_empty() {
        return RestoreResult {
            text: translated.to_owned(),
            missing_tokens: Vec::new(),
        };
    }

    match protected.style {
        ProtectionStyle::HtmlSpan => restore_html_spans(protected, translated),
        ProtectionStyle::OpaqueToken => restore_opaque_tokens(protected, translated),
    }
}

/// Escape raw text as HTML and map newlines to `<br>` tags (escape first so literal
/// `<br>` in source code becomes `&lt;br&gt;` and round-trips losslessly).
fn encode_html_fragment(raw: &str) -> String {
    let escaped = html_escape::encode_text(raw);
    escaped.replace("\r\n", "\r<br>").replace('\n', "<br>")
}

/// Restore `<br>` tags to `\n` (preserving `\r<br>` -> `\r\n`) and decode HTML entities strictly once.
fn decode_html_fragment(raw: &str) -> String {
    let with_newlines = RE_BR_TAG.replace_all(raw, "\n");
    html_escape::decode_html_entities(&with_newlines).into_owned()
}

fn restore_html_spans(protected: &ProtectedText, translated: &str) -> RestoreResult {
    let mut text = String::with_capacity(translated.len());
    let mut last_end = 0usize;

    for caps in RE_NOTRANSLATE_SPAN.captures_iter(translated) {
        let Some(full_match) = caps.get(0) else {
            continue;
        };
        if full_match.start() > last_end {
            text.push_str(&decode_html_fragment(
                &translated[last_end..full_match.start()],
            ));
        }
        let inner = caps.get(1).map_or("", |m| m.as_str());
        text.push_str(&decode_html_fragment(inner));
        last_end = full_match.end();
    }
    if last_end < translated.len() {
        text.push_str(&decode_html_fragment(&translated[last_end..]));
    }

    let mut missing_tokens = Vec::new();
    for ph in &protected.placeholders {
        let rep_lf: Cow<'_, str> = if ph.replacement.contains('\r') {
            Cow::Owned(ph.replacement.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(ph.replacement.as_str())
        };
        let orig_lf: Cow<'_, str> = if ph.original.contains('\r') {
            Cow::Owned(ph.original.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(ph.original.as_str())
        };
        // Restore exact CRLF line endings for protected spans whose source contained CRLF.
        if ph.replacement.contains("\r\n")
            && !text.contains(&ph.replacement)
            && text.contains(rep_lf.as_ref())
        {
            text = text.replace(rep_lf.as_ref(), &ph.replacement);
        }
        if !text.contains(&ph.replacement)
            && !text.contains(&ph.original)
            && !text.contains(rep_lf.as_ref())
            && !text.contains(orig_lf.as_ref())
        {
            missing_tokens.push(ph.original.clone());
        }
    }

    RestoreResult {
        text,
        missing_tokens,
    }
}

fn restore_opaque_tokens(protected: &ProtectedText, translated: &str) -> RestoreResult {
    let mut text = translated.to_owned();
    let mut missing_tokens = Vec::new();

    // Restore longest tokens first so __RST10__ never collides with __RST1__.
    let mut order: Vec<usize> = (0..protected.placeholders.len()).collect();
    order.sort_by(|a, b| {
        protected.placeholders[*b]
            .token
            .len()
            .cmp(&protected.placeholders[*a].token.len())
            .then_with(|| b.cmp(a))
    });

    for idx in order {
        let ph = &protected.placeholders[idx];
        if text.contains(&ph.token) {
            text = text.replace(&ph.token, &ph.replacement);
            continue;
        }
        // Tolerate whitespace or case tweaks introduced by MT/LLM engines (e.g. "__ rst 0 __")
        // without recompiling a regex per missing token.
        if let Some(replaced) = replace_tolerant_token(&text, &ph.token, &ph.replacement) {
            text = replaced;
            continue;
        }
        missing_tokens.push(ph.token.clone());
    }

    RestoreResult {
        text,
        missing_tokens,
    }
}

fn split_token_parts(token: &str) -> Option<(&str, &str)> {
    let core = token.strip_prefix("__")?.strip_suffix("__")?;
    let digit_start = core
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let (prefix, digits) = core.split_at(digit_start);
    if prefix.is_empty() || digits.is_empty() {
        return None;
    }
    Some((prefix, digits))
}

fn replace_tolerant_token(text: &str, token: &str, replacement: &str) -> Option<String> {
    let (prefix, digits) = split_token_parts(token)?;
    let mut out: Option<String> = None;
    let mut last_copied = 0usize;
    let mut search_from = 0usize;

    while let Some(rel) = text.get(search_from..)?.find("__") {
        let start = search_from + rel;
        let mut cursor = start + 2;
        cursor = skip_ws(text, cursor);
        let Some(after_prefix) = match_ascii_ci(text, cursor, prefix) else {
            search_from = start + 2;
            continue;
        };
        cursor = skip_ws(text, after_prefix);
        let Some(after_digits) = match_ascii_ci(text, cursor, digits) else {
            search_from = start + 2;
            continue;
        };
        cursor = skip_ws(text, after_digits);
        if text.get(cursor..).is_some_and(|s| s.starts_with("__")) {
            let end = cursor + 2;
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last_copied..start]);
            buf.push_str(replacement);
            last_copied = end;
            search_from = end;
        } else {
            search_from = start + 2;
        }
    }

    if let Some(mut buf) = out {
        buf.push_str(&text[last_copied..]);
        Some(buf)
    } else {
        None
    }
}

fn skip_ws(text: &str, mut cursor: usize) -> usize {
    if let Some(rest) = text.get(cursor..) {
        for ch in rest.chars() {
            if ch.is_whitespace() {
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    cursor
}

fn match_ascii_ci(text: &str, cursor: usize, expected: &str) -> Option<usize> {
    let end = cursor.checked_add(expected.len())?;
    let slice = text.get(cursor..end)?;
    slice.eq_ignore_ascii_case(expected).then_some(end)
}

fn unique_token_prefix(text: &str, glossary: &Glossary) -> String {
    let mut prefix = "__RST".to_owned();
    let contains_prefix = |p: &str| -> bool {
        if text.contains(p) {
            return true;
        }
        glossary.is_enabled() && glossary.terms().iter().any(|(_, dst)| dst.contains(p))
    };
    while contains_prefix(&prefix) {
        prefix.push('X');
    }
    prefix
}

fn apply_url_rule(
    segments: &mut Vec<Segment<'_>>,
    placeholders: &mut Vec<Placeholder>,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                for mat in RE_URL.find_iter(text) {
                    let trimmed_len = trim_url_trailing_punct(mat.as_str());
                    if trimmed_len == 0 {
                        continue;
                    }
                    let mat_end = mat.start() + trimmed_len;
                    if mat.start() > cursor {
                        segments.push(Segment::Plain(&text[cursor..mat.start()]));
                    }
                    let original = text[mat.start()..mat_end].to_owned();
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        replacement: original.clone(),
                        original,
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = mat_end;
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(&text[cursor..]));
                }
            }
        }
    }
}

fn trim_url_trailing_punct(raw: &str) -> usize {
    let mut end = raw.len();
    loop {
        let slice = &raw[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            end -= last.len_utf8();
        } else if last == ')' {
            let opens = slice.chars().filter(|&c| c == '(').count();
            let closes = slice.chars().filter(|&c| c == ')').count();
            if closes > opens {
                end -= last.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    end
}

fn apply_printf_rule(
    segments: &mut Vec<Segment<'_>>,
    placeholders: &mut Vec<Placeholder>,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                for mat in RE_PRINTF.find_iter(text) {
                    // Reject bare specifiers immediately followed by ASCII letters (e.g. "%done"),
                    // while allowing qualified format specifiers adjacent to units (e.g. "%.2fms").
                    let is_bare_single = mat.as_str().len() == 2 && !mat.as_str().ends_with('%');
                    if is_bare_single
                        && text[mat.end()..]
                            .chars()
                            .next()
                            .is_some_and(|ch| ch.is_ascii_alphabetic())
                    {
                        continue;
                    }
                    if mat.start() > cursor {
                        segments.push(Segment::Plain(&text[cursor..mat.start()]));
                    }
                    let original = mat.as_str().to_owned();
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        replacement: original.clone(),
                        original,
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = mat.end();
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(&text[cursor..]));
                }
            }
        }
    }
}

fn apply_regex_rule(
    segments: &mut Vec<Segment<'_>>,
    placeholders: &mut Vec<Placeholder>,
    re: &Regex,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                for mat in re.find_iter(text) {
                    if mat.start() > cursor {
                        segments.push(Segment::Plain(&text[cursor..mat.start()]));
                    }
                    let original = mat.as_str().to_owned();
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        replacement: original.clone(),
                        original,
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = mat.end();
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(&text[cursor..]));
                }
            }
        }
    }
}

fn apply_term_regex_rule(
    segments: &mut Vec<Segment<'_>>,
    placeholders: &mut Vec<Placeholder>,
    re: &Regex,
    glossary: &Glossary,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                for mat in re.find_iter(text) {
                    if mat.start() > cursor {
                        segments.push(Segment::Plain(&text[cursor..mat.start()]));
                    }
                    let matched = mat.as_str();
                    let replacement = glossary
                        .lookup_term_override(matched)
                        .map_or_else(|| matched.to_owned(), str::to_owned);
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        original: matched.to_owned(),
                        replacement,
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = mat.end();
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(&text[cursor..]));
                }
            }
        }
    }
}

fn apply_term_rule(
    segments: &mut Vec<Segment<'_>>,
    placeholders: &mut Vec<Placeholder>,
    term: &str,
    mode: TermMode<'_>,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                while let Some((start, end)) = find_term_span(text, term, cursor) {
                    if start > cursor {
                        segments.push(Segment::Plain(&text[cursor..start]));
                    }
                    let matched = text[start..end].to_owned();
                    let replacement = match mode {
                        TermMode::Override(dst) => dst.to_owned(),
                        TermMode::PreserveMatched => matched.clone(),
                    };
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        original: matched,
                        replacement,
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = end;
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(&text[cursor..]));
                }
            }
        }
    }
}
