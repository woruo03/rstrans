//! Fast local script/language detection and bidirectional target selection.

/// Script bucket counters used by [`detect_language`].
#[derive(Default)]
struct ScriptCounts {
    cjk: usize,
    kana: usize,
    hangul: usize,
    latin: usize,
    cyrillic: usize,
    arabic: usize,
    greek: usize,
    thai: usize,
    hebrew: usize,
}

impl ScriptCounts {
    fn from_text(text: &str) -> Self {
        let mut counts = Self::default();
        for ch in text.chars() {
            match ch {
                '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' => {
                    counts.kana += 1;
                }
                '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' => {
                    counts.hangul += 1;
                }
                '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' => {
                    counts.cjk += 1;
                }
                '\u{0400}'..='\u{052F}' => counts.cyrillic += 1,
                '\u{0600}'..='\u{06FF}' => counts.arabic += 1,
                '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => counts.greek += 1,
                '\u{0E00}'..='\u{0E7F}' => counts.thai += 1,
                '\u{0590}'..='\u{05FF}' => counts.hebrew += 1,
                c if c.is_ascii_alphabetic()
                    || ('\u{00C0}'..='\u{024F}').contains(&c)
                    || ('\u{1EA0}'..='\u{1EF9}').contains(&c) =>
                {
                    counts.latin += 1;
                }
                _ => {}
            }
        }
        counts
    }

    fn total_letters(&self) -> usize {
        self.cjk
            + self.kana
            + self.hangul
            + self.latin
            + self.cyrillic
            + self.arabic
            + self.greek
            + self.thai
            + self.hebrew
    }
}

/// Detect the dominant script/language of `text` locally with zero network calls.
///
/// Returns one of `"zh"`, `"ja"`, `"ko"`, `"en"`, `"ru"`, `"ar"`, `"el"`, `"th"`, `"he"`,
/// or `"und"` when no alphabetic or ideographic characters are present.
pub fn detect_language(text: &str) -> &'static str {
    let counts = ScriptCounts::from_text(text);
    let total = counts.total_letters();
    if total == 0 {
        return "und";
    }

    // Japanese mixes Hiragana/Katakana with Kanji; avoid integer-division false positives
    // such as "a a a あ" (1 kana vs 3 latin).
    if counts.kana > 0
        && counts.kana + counts.cjk >= counts.hangul
        && (counts.kana + counts.cjk) * 2 > counts.latin
    {
        return "ja";
    }
    if counts.hangul > 0 && counts.hangul * 3 >= total {
        return "ko";
    }
    if counts.cjk > 0 && counts.cjk * 10 >= total * 3 {
        return "zh";
    }

    let candidates = [
        (counts.cyrillic, "ru"),
        (counts.arabic, "ar"),
        (counts.greek, "el"),
        (counts.thai, "th"),
        (counts.hebrew, "he"),
        (counts.latin, "en"),
        (counts.cjk, "zh"),
        (counts.hangul, "ko"),
        (counts.kana, "ja"),
    ];

    candidates
        .into_iter()
        .max_by_key(|(count, _)| *count)
        .filter(|(count, _)| *count > 0)
        .map_or("und", |(_, code)| code)
}

/// Return the lowercase base language subtag (e.g. `"zh-CN"` -> `"zh"`).
pub fn base_lang(code: &str) -> String {
    let first = code.trim().split(['-', '_']).next().unwrap_or_default();
    first.to_ascii_lowercase()
}

/// Return `true` when `text` appears to already be written in `target`.
///
/// Handles region subtags such as `"zh-CN"`, `"zh-TW"`, `"zh-Hans"`, `"zh-Hant"`,
/// as well as `"ja"`, `"ko"`, `"ru"`, `"ar"`, `"el"`, `"th"`, `"he"`, and `"en"`.
///
/// # Limitations
/// Detection is strictly script-based with zero network calls:
/// - It cannot distinguish Latin-script languages (e.g. French, German, Spanish) from English.
/// - It cannot distinguish Simplified (`zh-CN`/`zh-Hans`) from Traditional (`zh-TW`/`zh-Hant`) Han text.
pub fn is_target_language(text: &str, target: &str) -> bool {
    let counts = ScriptCounts::from_text(text);
    let total = counts.total_letters();
    if total == 0 {
        return false;
    }

    let target_base = base_lang(target);
    match target_base.as_str() {
        "zh" => counts.kana == 0 && counts.cjk > 0 && counts.cjk * 2 > total,
        "ja" => counts.kana > 0 && (counts.kana + counts.cjk) * 10 >= total * 3,
        "ko" => counts.hangul > 0 && counts.hangul * 10 >= total * 3,
        "ru" | "uk" | "bg" => counts.cyrillic > 0 && counts.cyrillic * 2 >= total,
        "ar" | "fa" | "ur" => counts.arabic > 0 && counts.arabic * 2 >= total,
        "el" => counts.greek > 0 && counts.greek * 2 >= total,
        "th" => counts.thai > 0 && counts.thai * 2 >= total,
        "he" => counts.hebrew > 0 && counts.hebrew * 2 >= total,
        "en" => {
            counts.cjk == 0
                && counts.kana == 0
                && counts.hangul == 0
                && counts.cyrillic == 0
                && counts.arabic == 0
                && counts.greek == 0
                && counts.thai == 0
                && counts.hebrew == 0
                && counts.latin > 0
                && counts.latin * 10 >= total * 7
        }
        _ => detect_language(text) == target_base,
    }
}

/// Choose the target language for bidirectional replacement.
///
/// When `text` is already written in `target`, returns `secondary`; otherwise returns `target`.
pub fn resolve_bidirectional_target(text: &str, target: &str, secondary: &str) -> String {
    if is_target_language(text, target) {
        secondary.to_owned()
    } else {
        target.to_owned()
    }
}

/// Return `true` when `text` contains no meaningful letters or digits to translate.
pub fn is_noise_text(text: &str) -> bool {
    !text.chars().any(char::is_alphabetic)
}
