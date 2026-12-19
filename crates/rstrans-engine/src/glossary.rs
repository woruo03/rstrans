//! Built-in CS/tech terminology preset merged with user `GlossaryConfig`.

use std::collections::BTreeSet;

use rstrans_protocol::config::GlossaryConfig;

/// Default technical terms preserved verbatim when `use_builtin_tech_terms` is enabled.
pub const BUILTIN_TECH_DNT: &[&str] = &[
    "borrow checker",
    "VS Code",
    "Node.js",
    "TypeScript",
    "JavaScript",
    "Kubernetes",
    "GraphQL",
    "Webview",
    "SQLite",
    "GitHub",
    "Docker",
    "Python",
    "tokio",
    "serde",
    "reqwest",
    "rayon",
    "rustc",
    "cargo",
    "clippy",
    "crate",
    "trait",
    "lifetime",
    "async",
    "await",
    "mutex",
    "HTTPS",
    "OAuth",
    "POSIX",
    "Regex",
    "Clang",
    "LLVM",
    "SIMD",
    "UTF-16",
    "UTF-8",
    "HTTP",
    "HTML",
    "JSON",
    "YAML",
    "TOML",
    "gRPC",
    "REST",
    "UUID",
    "wasm",
    "Rust",
    "CSS",
    "DOM",
    "SQL",
    "LRU",
    "JWT",
    "SDK",
    "IDE",
    "API",
    "CLI",
    "RPC",
    "LSP",
    "AST",
    "URL",
    "URI",
    "TCP",
    "UDP",
    "TLS",
    "SSH",
    "DNS",
    "EOF",
    "NaN",
    "CPU",
    "GPU",
    "RAM",
    "GCC",
    "XML",
    "Git",
    "PR",
    "CI",
    "CD",
];

/// Compiled glossary used for placeholder protection and LLM prompt injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glossary {
    enabled: bool,
    do_not_translate: Vec<String>,
    terms: Vec<(String, String)>,
    hash: String,
}

impl Glossary {
    /// Build a compiled [`Glossary`] from runtime [`GlossaryConfig`].
    pub fn from_config(config: &GlossaryConfig) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(if config.enabled { b"1" } else { b"0" });
        hasher.update(if config.use_builtin_tech_terms {
            b"1"
        } else {
            b"0"
        });

        if !config.enabled {
            return Self {
                enabled: false,
                do_not_translate: Vec::new(),
                terms: Vec::new(),
                hash: hasher.finalize().to_hex().to_string(),
            };
        }

        let mut dnt_set = BTreeSet::new();
        if config.use_builtin_tech_terms {
            for term in BUILTIN_TECH_DNT {
                dnt_set.insert((*term).to_owned());
            }
        }
        for term in &config.do_not_translate {
            let trimmed = term.trim();
            if !trimmed.is_empty() {
                dnt_set.insert(trimmed.to_owned());
            }
        }

        let mut terms: Vec<(String, String)> = config
            .terms
            .iter()
            .filter_map(|(k, v)| {
                let key = k.trim();
                let val = v.trim();
                if key.is_empty() || val.is_empty() {
                    None
                } else {
                    Some((key.to_owned(), val.to_owned()))
                }
            })
            .collect();

        // Sort longest-first so multi-word terms win over shorter substrings.
        let mut do_not_translate: Vec<String> = dnt_set.into_iter().collect();
        do_not_translate.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        terms.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        for term in &do_not_translate {
            hasher.update(b"\x01");
            hasher.update(term.as_bytes());
        }
        for (src, dst) in &terms {
            hasher.update(b"\x02");
            hasher.update(src.as_bytes());
            hasher.update(b"=");
            hasher.update(dst.as_bytes());
        }

        Self {
            enabled: true,
            do_not_translate,
            terms,
            hash: hasher.finalize().to_hex().to_string(),
        }
    }

    /// Return whether glossary protection is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Return a stable BLAKE3 hash summarizing the active glossary for cache keys.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return deduplicated do-not-translate terms ordered longest-first.
    pub fn do_not_translate(&self) -> &[String] {
        &self.do_not_translate
    }

    /// Return explicit `(source, target)` term overrides ordered longest-first.
    pub fn terms(&self) -> &[(String, String)] {
        &self.terms
    }

    /// Return explicit glossary terms appearing in `text` (case-insensitive boundary check).
    pub fn match_terms(&self, text: &str) -> Vec<(&str, &str)> {
        if !self.enabled {
            return Vec::new();
        }
        self.terms
            .iter()
            .filter(|(src, _)| contains_term(text, src))
            .map(|(src, dst)| (src.as_str(), dst.as_str()))
            .collect()
    }

    /// Return do-not-translate terms appearing in `text` (case-insensitive boundary check).
    pub fn match_dnt(&self, text: &str) -> Vec<&str> {
        if !self.enabled {
            return Vec::new();
        }
        self.do_not_translate
            .iter()
            .filter(|term| contains_term(text, term))
            .map(String::as_str)
            .collect()
    }

    /// Build a concise glossary instruction block for LLM system prompts matching `texts`.
    pub fn format_prompt_fragment(&self, texts: &[&str]) -> Option<String> {
        if !self.enabled {
            return None;
        }

        let mut matched_terms = BTreeSet::new();
        let mut matched_dnt = BTreeSet::new();
        for text in texts {
            for (src, dst) in self.match_terms(text) {
                matched_terms.insert((src, dst));
            }
            for term in self.match_dnt(text) {
                matched_dnt.insert(term);
            }
        }

        if matched_terms.is_empty() && matched_dnt.is_empty() {
            return None;
        }

        let mut lines = Vec::new();
        if !matched_terms.is_empty() {
            lines.push("Mandatory glossary translations:".to_owned());
            for (src, dst) in matched_terms {
                lines.push(format!("- \"{src}\" -> \"{dst}\""));
            }
        }
        if !matched_dnt.is_empty() {
            let list: Vec<&str> = matched_dnt.into_iter().collect();
            lines.push(format!(
                "Keep these technical terms verbatim (do not translate): {}.",
                list.join(", ")
            ));
        }

        Some(lines.join("\n"))
    }
}

/// Check whether `term` occurs in `haystack` with ASCII word-boundary semantics.
pub(crate) fn contains_term(haystack: &str, term: &str) -> bool {
    find_term_span(haystack, term, 0).is_some()
}

/// Find the first byte range `(start, end)` of `term` in `haystack[from..]`,
/// matching ASCII case-insensitively and honoring ASCII alphanumeric boundaries.
pub(crate) fn find_term_span(haystack: &str, term: &str, from: usize) -> Option<(usize, usize)> {
    if term.is_empty() || from >= haystack.len() {
        return None;
    }

    let term_lower = term.to_lowercase();
    let hay_slice = &haystack[from..];

    if term.is_ascii() {
        let term_bytes = term_lower.as_bytes();
        let hay_bytes = hay_slice.as_bytes();
        if term_bytes.len() > hay_bytes.len() {
            return None;
        }
        let check_left = term_bytes[0].is_ascii_alphanumeric() || term_bytes[0] == b'_';
        let check_right = term_bytes[term_bytes.len() - 1].is_ascii_alphanumeric()
            || term_bytes[term_bytes.len() - 1] == b'_';

        let mut idx = 0;
        while idx + term_bytes.len() <= hay_bytes.len() {
            let window = &hay_bytes[idx..idx + term_bytes.len()];
            if window.eq_ignore_ascii_case(term_bytes) {
                let abs_start = from + idx;
                let abs_end = abs_start + term_bytes.len();
                let left_ok = !check_left
                    || abs_start == 0
                    || !is_word_byte(haystack.as_bytes()[abs_start - 1]);
                let right_ok = !check_right
                    || abs_end == haystack.len()
                    || !is_word_byte(haystack.as_bytes()[abs_end]);
                if left_ok && right_ok {
                    return Some((abs_start, abs_end));
                }
            }
            idx += 1;
        }
        None
    } else {
        // Unicode / CJK substring match.
        hay_slice
            .find(term)
            .map(|rel| (from + rel, from + rel + term.len()))
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
