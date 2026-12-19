//! Collision-resistant cache key construction using length-prefixed BLAKE3 hashing.

use std::borrow::Cow;

/// Identifies a unique cached translation entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// Translation provider identifier (e.g. `"google2"`, `"bing"`).
    pub provider_id: String,
    /// Source language code or `"auto"`.
    pub source_lang: String,
    /// Target language code (e.g. `"zh-CN"`, `"en"`).
    pub target_lang: String,
    /// Translation mode discriminator (e.g. `"hover"`, `"viewport"`, `"varName"`).
    pub mode: String,
    /// Source text to be translated.
    pub text: String,
}

impl CacheKey {
    /// Construct a new cache key from its logical components.
    pub fn new(
        provider_id: impl Into<String>,
        source_lang: impl Into<String>,
        target_lang: impl Into<String>,
        mode: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            mode: mode.into(),
            text: text.into(),
        }
    }

    /// Compute a lowercase hex BLAKE3 digest using length-prefixed field encoding.
    ///
    /// Length-prefixing each component guarantees that moving characters across
    /// field boundaries never produces the same hash input.
    pub fn digest(&self) -> String {
        let normalized = normalize_text(&self.text);
        let mut hasher = blake3::Hasher::new();
        update_len_prefixed(&mut hasher, &self.provider_id);
        update_len_prefixed(&mut hasher, &self.source_lang);
        update_len_prefixed(&mut hasher, &self.target_lang);
        update_len_prefixed(&mut hasher, &self.mode);
        update_len_prefixed(&mut hasher, &normalized);
        hasher.finalize().to_hex().to_string()
    }
}

/// Normalize line endings to `\n` and trim outer whitespace without altering internal spacing.
pub(crate) fn normalize_text(text: &str) -> Cow<'_, str> {
    let trimmed = text.trim();
    if trimmed.contains('\r') {
        Cow::Owned(trimmed.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(trimmed)
    }
}

fn update_len_prefixed(hasher: &mut blake3::Hasher, value: &str) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_le_bytes());
    hasher.update(value.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_deterministic_hex() {
        let key = CacheKey::new("google2", "en", "zh-CN", "hover", "hello world");
        let d1 = key.digest();
        let d2 = key.digest();
        assert_eq!(d1, d2, "digest must be deterministic");
        assert_eq!(d1.len(), 64, "blake3 hex digest must be 64 characters");
    }

    #[test]
    fn digest_avoids_boundary_collisions() {
        let keys = [
            CacheKey::new("ab", "c", "d", "e", "fg"),
            CacheKey::new("a", "bc", "d", "e", "fg"),
            CacheKey::new("a", "b", "cd", "e", "fg"),
            CacheKey::new("a", "b", "c", "de", "fg"),
            CacheKey::new("a", "b", "c", "d", "efg"),
            CacheKey::new("a", "b", "c", "d", "e\0fg"),
        ];
        let digests: Vec<String> = keys.iter().map(CacheKey::digest).collect();
        for i in 0..digests.len() {
            for j in (i + 1)..digests.len() {
                assert_ne!(
                    digests[i], digests[j],
                    "distinct field splits {i} and {j} must not collide"
                );
            }
        }
    }

    #[test]
    fn digest_normalizes_crlf_and_outer_whitespace() {
        let lf = CacheKey::new("google2", "en", "zh-CN", "viewport", "line1\nline2");
        let crlf = CacheKey::new("google2", "en", "zh-CN", "viewport", "  line1\r\nline2  \n");
        let cr = CacheKey::new("google2", "en", "zh-CN", "viewport", "\tline1\rline2\r");
        assert_eq!(
            lf.digest(),
            crlf.digest(),
            "CRLF and outer whitespace must match LF"
        );
        assert_eq!(
            lf.digest(),
            cr.digest(),
            "CR and outer whitespace must match LF"
        );

        let indented = CacheKey::new("google2", "en", "zh-CN", "viewport", "line1\n  line2");
        assert_ne!(
            lf.digest(),
            indented.digest(),
            "internal whitespace differences must remain distinct"
        );
    }
}
