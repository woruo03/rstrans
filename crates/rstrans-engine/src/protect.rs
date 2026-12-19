//! Placeholder, code, URL, format-specifier, and glossary term protection.
//!
//! Uses a segment-based masking pipeline so earlier rules (fenced code, inline code, URLs)
//! are never double-masked by later rules (format specifiers, glossary terms).

use std::sync::LazyLock;

use regex::Regex;

use crate::glossary::{Glossary, find_term_span};

static RE_FENCED_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?```").expect("valid fenced code regex"));
static RE_INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`\n]+`").expect("valid inline code regex"));
static RE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>"')\]]+"#).expect("valid URL regex"));
static RE_DOLLAR_BRACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{[A-Za-z_][A-Za-z0-9_.\-]*\}").expect("valid dollar-brace regex")
});
static RE_BRACE_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[A-Za-z0-9_.:,\-]*\}").expect("valid brace placeholder regex"));
static RE_PRINTF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"%(?:\d+\$)?[+\- #0]*(?:\d+|\*)?(?:\.(?:\d+|\*))?[sdifuxXoeEgGvVp%]")
        .expect("valid printf regex")
});
static RE_NOTRANSLATE_SPAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<span\b[^>]*\bclass\s*=\s*["']notranslate["'][^>]*>(.*?)</span>"#)
        .expect("valid notranslate span regex")
});

/// Wire format used to shield protected spans during translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtectionStyle {
    /// HTML `<span class="notranslate" translate="no">...</span>` wrappers (for `google2`, `bing`).
    HtmlSpan,
    /// Opaque `__RST{n}__` placeholder tokens (for `google1`, `openaiCompatible`).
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

enum Segment {
    Plain(String),
    Protected(usize),
}

/// Mask code blocks, inline code, URLs, format placeholders, and glossary terms in `text`.
pub fn protect(text: &str, style: ProtectionStyle, glossary: &Glossary) -> ProtectedText {
    let mut segments = vec![Segment::Plain(text.to_owned())];
    let mut placeholders: Vec<Placeholder> = Vec::new();
    let token_prefix = unique_token_prefix(text);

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
    // 3. URLs
    apply_regex_rule(&mut segments, &mut placeholders, &RE_URL, &token_prefix);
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
    apply_regex_rule(&mut segments, &mut placeholders, &RE_PRINTF, &token_prefix);

    // 5. Explicit glossary terms (source -> target replacement)
    if glossary.is_enabled() {
        for (src, dst) in glossary.terms() {
            apply_term_rule(&mut segments, &mut placeholders, src, dst, &token_prefix);
        }
        // 6. Do-not-translate terms
        for term in glossary.do_not_translate() {
            apply_term_rule(&mut segments, &mut placeholders, term, term, &token_prefix);
        }
    }

    let mut masked = String::with_capacity(text.len() + placeholders.len() * 24);
    for seg in segments {
        match seg {
            Segment::Plain(s) => masked.push_str(&s),
            Segment::Protected(idx) => {
                let ph = &placeholders[idx];
                match style {
                    ProtectionStyle::HtmlSpan => {
                        let escaped = html_escape::encode_text(&ph.replacement);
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
    if protected.placeholders.is_empty() {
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

fn restore_html_spans(protected: &ProtectedText, translated: &str) -> RestoreResult {
    let unwrapped = RE_NOTRANSLATE_SPAN.replace_all(translated, |caps: &regex::Captures<'_>| {
        let inner = caps.get(1).map_or("", |m| m.as_str());
        html_escape::decode_html_entities(inner).into_owned()
    });
    let text = unwrapped.into_owned();

    let mut missing_tokens = Vec::new();
    for ph in &protected.placeholders {
        if !text.contains(&ph.replacement) && !text.contains(&ph.original) {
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
        // Tolerate whitespace or case tweaks introduced by MT/LLM engines (e.g. "__ rst0 __").
        let tolerant = build_tolerant_token_regex(&ph.token);
        if let Some(re) = tolerant
            && re.is_match(&text)
        {
            text = re
                .replace_all(&text, regex::NoExpand(ph.replacement.as_str()))
                .into_owned();
            continue;
        }
        missing_tokens.push(ph.token.clone());
    }

    RestoreResult {
        text,
        missing_tokens,
    }
}

fn build_tolerant_token_regex(token: &str) -> Option<Regex> {
    let trimmed = token.trim_matches('_');
    if trimmed.is_empty() {
        return None;
    }
    let pattern = format!(r"(?i)__\s*{}\s*__", regex::escape(trimmed));
    Regex::new(&pattern).ok()
}

fn unique_token_prefix(text: &str) -> String {
    let mut prefix = "__RST".to_owned();
    while text.contains(&prefix) {
        prefix.push('X');
    }
    prefix
}

fn apply_regex_rule(
    segments: &mut Vec<Segment>,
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
                for mat in re.find_iter(&text) {
                    if mat.start() > cursor {
                        segments.push(Segment::Plain(text[cursor..mat.start()].to_owned()));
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
                    segments.push(Segment::Plain(text[cursor..].to_owned()));
                }
            }
        }
    }
}

fn apply_term_rule(
    segments: &mut Vec<Segment>,
    placeholders: &mut Vec<Placeholder>,
    term: &str,
    replacement: &str,
    token_prefix: &str,
) {
    let old = std::mem::take(segments);
    segments.reserve(old.len());

    for seg in old {
        match seg {
            Segment::Protected(idx) => segments.push(Segment::Protected(idx)),
            Segment::Plain(text) => {
                let mut cursor = 0;
                while let Some((start, end)) = find_term_span(&text, term, cursor) {
                    if start > cursor {
                        segments.push(Segment::Plain(text[cursor..start].to_owned()));
                    }
                    let matched = text[start..end].to_owned();
                    let idx = placeholders.len();
                    placeholders.push(Placeholder {
                        token: format!("{token_prefix}{idx}__"),
                        original: matched,
                        replacement: replacement.to_owned(),
                    });
                    segments.push(Segment::Protected(idx));
                    cursor = end;
                }
                if cursor < text.len() {
                    segments.push(Segment::Plain(text[cursor..].to_owned()));
                }
            }
        }
    }
}
