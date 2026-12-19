//! Runtime configuration schema mirroring VS Code `settings.json`.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Supported translation provider backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderType {
    /// Google Translate mobile/web v2 endpoint.
    Google2,
    /// Google Translate legacy v1 endpoint.
    Google1,
    /// Microsoft Bing Translator endpoint.
    Bing,
    /// OpenAI-compatible chat completions endpoint.
    OpenaiCompatible,
}

/// Per-provider token-bucket rate limit configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RateLimitConfig {
    /// Maximum concurrent in-flight HTTP requests.
    pub max_concurrency: usize,
    /// Sustained request refill rate per second.
    pub requests_per_sec: f64,
    /// Maximum burst token capacity.
    pub burst: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 2,
            requests_per_sec: 4.0,
            burst: 8,
        }
    }
}

/// Per-provider batching thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BatchConfig {
    /// Maximum items packed into a single provider request.
    pub max_items: usize,
    /// Maximum combined character count per batch request.
    pub max_chars: usize,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            max_items: 20,
            max_chars: 4000,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Configuration for a single translation provider instance.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderConfig {
    /// Unique identifier for this provider instance.
    pub id: String,
    /// Backend protocol implementation to use.
    pub r#type: ProviderType,
    /// Whether this provider participates in routing.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional mirror hostname override for web providers.
    pub mirror: Option<String>,
    /// Optional base URL override for custom or OpenAI-compatible endpoints.
    pub base_url: Option<String>,
    /// Optional model identifier for LLM providers.
    pub model: Option<String>,
    /// Optional VS Code `SecretStorage` key name for API key resolution.
    pub api_key_secret: Option<String>,
    /// Optional environment variable name for API key resolution.
    pub api_key_env: Option<String>,
    /// Resolved API key value (redacted in `Debug` output).
    pub api_key: Option<String>,
    /// Optional rate limiter override for this provider.
    pub rate_limit: Option<RateLimitConfig>,
    /// Optional batching override for this provider.
    pub batch: Option<BatchConfig>,
    /// Optional HTTP request timeout override in milliseconds.
    pub timeout_ms: Option<u64>,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_key = self.api_key.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("type", &self.r#type)
            .field("enabled", &self.enabled)
            .field("mirror", &self.mirror)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_secret", &self.api_key_secret)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &redacted_key)
            .field("rate_limit", &self.rate_limit)
            .field("batch", &self.batch)
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self::default_google2()
    }
}

impl ProviderConfig {
    /// Return the default built-in `google2` provider configuration.
    pub fn default_google2() -> Self {
        Self {
            id: "google2".to_owned(),
            r#type: ProviderType::Google2,
            enabled: true,
            mirror: None,
            base_url: None,
            model: None,
            api_key_secret: None,
            api_key_env: None,
            api_key: None,
            rate_limit: None,
            batch: None,
            timeout_ms: None,
        }
    }
}

/// Source and target language settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LanguagesConfig {
    /// Source language code or `"auto"` for detection.
    pub source: String,
    /// Primary target language code.
    pub target: String,
    /// Secondary language code used for bidirectional replace.
    pub secondary: String,
    /// Skip translating segments already written in the target language.
    pub skip_if_target_lang: bool,
}

impl Default for LanguagesConfig {
    fn default() -> Self {
        Self {
            source: "auto".to_owned(),
            target: "zh-CN".to_owned(),
            secondary: "en".to_owned(),
            skip_if_target_lang: true,
        }
    }
}

/// Network transport settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NetworkConfig {
    /// Optional HTTP or SOCKS proxy URL.
    pub proxy: Option<String>,
    /// Default request timeout in milliseconds.
    pub timeout_ms: u64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            timeout_ms: 15_000,
        }
    }
}

/// Circuit breaker backoff and threshold configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CircuitBreakerConfig {
    /// Base cooldown duration in seconds after non-CAPTCHA trips.
    pub base_cooldown_secs: u64,
    /// Base cooldown duration in seconds after CAPTCHA or 429 trips.
    pub captcha_base_cooldown_secs: u64,
    /// Maximum cooldown cap in seconds.
    pub max_cooldown_secs: u64,
    /// Consecutive failures required to open the circuit breaker.
    pub failure_threshold: u32,
    /// Fractional random jitter applied to cooldown durations.
    pub jitter_ratio: f64,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            base_cooldown_secs: 30,
            captcha_base_cooldown_secs: 60,
            max_cooldown_secs: 300,
            failure_threshold: 3,
            jitter_ratio: 0.1,
        }
    }
}

/// Translation cache capacity and TTL settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CacheConfig {
    /// Enable reading and writing cached translations.
    pub enabled: bool,
    /// Maximum entries kept in the in-memory LRU cache.
    pub max_memory_entries: usize,
    /// Maximum entries retained in the SQLite disk cache.
    pub max_disk_entries: usize,
    /// Entry time-to-live in days.
    pub ttl_days: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_memory_entries: 5_000,
            max_disk_entries: 100_000,
            ttl_days: 30,
        }
    }
}

/// Source extraction limits and filtering options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExtractConfig {
    /// Maximum document byte length eligible for tree-sitter parsing.
    pub max_file_size_bytes: usize,
    /// Merge contiguous single-line comments into one logical block.
    pub merge_adjacent_line_comments: bool,
    /// Ignore trivial string literals such as URLs, identifiers, or paths.
    pub filter_trivial_strings: bool,
}

impl Default for ExtractConfig {
    fn default() -> Self {
        Self {
            max_file_size_bytes: 2_097_152,
            merge_adjacent_line_comments: true,
            filter_trivial_strings: true,
        }
    }
}

/// How hover translations should be rendered relative to original text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HoverDisplayMode {
    /// Show only the translated text.
    #[default]
    Replace,
    /// Show the original text followed by the translation below it.
    AppendBelow,
}

/// Hover translation feature settings.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors VS Code settings.json hover flags"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HoverConfig {
    /// Enable automatic hover translation.
    pub enabled: bool,
    /// Hover debounce delay in milliseconds.
    pub debounce_ms: u64,
    /// Display mode for hover popups.
    pub content_mode: HoverDisplayMode,
    /// Translate comments on hover.
    pub translate_comments: bool,
    /// Translate string literals on hover.
    pub translate_strings: bool,
    /// Translate LSP hover documentation.
    pub translate_lsp: bool,
    /// Translate diagnostic messages on hover.
    pub translate_diagnostics: bool,
    /// Include an action link to replace the comment/selection inline.
    pub show_replace_action: bool,
}

impl Default for HoverConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            debounce_ms: 100,
            content_mode: HoverDisplayMode::Replace,
            translate_comments: true,
            translate_strings: true,
            translate_lsp: true,
            translate_diagnostics: true,
            show_replace_action: true,
        }
    }
}

/// Default rendering mode for browse-mode comment translation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BrowseViewMode {
    /// Render translation beside the original code.
    #[default]
    SideBySide,
    /// Visually replace original comment text with translated text.
    Replace,
}

/// Viewport comment browse-mode settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrowseConfig {
    /// Default view mode when enabling browse translation.
    pub default_view_mode: BrowseViewMode,
    /// Extra lines above and below the visible range to prefetch.
    pub viewport_buffer_lines: u32,
    /// Scroll debounce delay in milliseconds.
    pub scroll_debounce_ms: u64,
    /// Target column width for wrapped comment lines.
    pub max_line_width: usize,
    /// Temporarily reveal original text when the cursor enters a comment.
    pub auto_reveal_on_cursor: bool,
    /// Persist active browse URIs per workspace.
    pub remember_per_workspace: bool,
    /// URIs remembered for automatic browse activation.
    pub remembered_uris: Vec<String>,
}

impl Default for BrowseConfig {
    fn default() -> Self {
        Self {
            default_view_mode: BrowseViewMode::SideBySide,
            viewport_buffer_lines: 15,
            scroll_debounce_ms: 300,
            max_line_width: 80,
            auto_reveal_on_cursor: true,
            remember_per_workspace: false,
            remembered_uris: Vec::new(),
        }
    }
}

/// Identifier naming convention for variable-name generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NamingStyle {
    /// `camelCase` identifier style.
    #[serde(rename = "camelCase")]
    CamelCase,
    /// `PascalCase` identifier style.
    #[serde(rename = "PascalCase")]
    PascalCase,
    /// `snake_case` identifier style.
    #[serde(rename = "snake_case")]
    SnakeCase,
    /// `SCREAMING_SNAKE_CASE` identifier style.
    #[serde(rename = "SCREAMING_SNAKE_CASE")]
    ScreamingSnakeCase,
    /// `kebab-case` identifier style.
    #[serde(rename = "kebab-case")]
    KebabCase,
}

impl NamingStyle {
    /// Return all supported naming styles in default display order.
    pub fn default_styles() -> Vec<Self> {
        vec![
            Self::CamelCase,
            Self::PascalCase,
            Self::SnakeCase,
            Self::ScreamingSnakeCase,
            Self::KebabCase,
        ]
    }
}

/// Edit-assist settings for replacement and identifier generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EditAssistConfig {
    /// Automatically swap between target and secondary languages on replace.
    pub bidirectional_replace: bool,
    /// Preserve comment markers and indentation when replacing comments.
    pub preserve_comment_prefix: bool,
    /// Naming styles generated for variable-name translation.
    pub var_name_styles: Vec<NamingStyle>,
}

impl Default for EditAssistConfig {
    fn default() -> Self {
        Self {
            bidirectional_replace: true,
            preserve_comment_prefix: true,
            var_name_styles: NamingStyle::default_styles(),
        }
    }
}

/// Rendering mode for translated Markdown previews.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownViewMode {
    /// Show source and translation together per block.
    #[default]
    Bilingual,
    /// Show only the translated Markdown blocks.
    Replace,
}

/// Markdown preview translation settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MarkdownConfig {
    /// Default view mode for Markdown previews.
    pub default_view_mode: MarkdownViewMode,
    /// Edit debounce delay in milliseconds before re-rendering.
    pub edit_debounce_ms: u64,
    /// Keep editor and preview scroll positions synchronized.
    pub sync_scroll: bool,
}

impl Default for MarkdownConfig {
    fn default() -> Self {
        Self {
            default_view_mode: MarkdownViewMode::Bilingual,
            edit_debounce_ms: 400,
            sync_scroll: true,
        }
    }
}

/// Glossary and term-protection settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GlossaryConfig {
    /// Enable glossary protection and substitution.
    pub enabled: bool,
    /// Include the built-in technical terminology dictionary.
    pub use_builtin_tech_terms: bool,
    /// Terms that must be preserved verbatim during translation.
    pub do_not_translate: Vec<String>,
    /// Explicit source-to-target terminology overrides.
    pub terms: BTreeMap<String, String>,
}

impl Default for GlossaryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            use_builtin_tech_terms: true,
            do_not_translate: Vec::new(),
            terms: BTreeMap::new(),
        }
    }
}

/// Sidebar UI and history retention settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SidebarConfig {
    /// Record ad-hoc translations in persistent history.
    pub history_enabled: bool,
    /// Maximum number of history entries retained.
    pub max_history_entries: usize,
}

impl Default for SidebarConfig {
    fn default() -> Self {
        Self {
            history_enabled: true,
            max_history_entries: 200,
        }
    }
}

/// Daemon log verbosity level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    /// Error events only.
    Error,
    /// Warnings and errors.
    Warn,
    /// Informational lifecycle and summary logs.
    #[default]
    Info,
    /// Detailed debugging output.
    Debug,
    /// Verbose trace output.
    Trace,
}

/// Logging configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LoggingConfig {
    /// Active log filter level.
    pub level: LogLevel,
}

fn default_providers() -> Vec<ProviderConfig> {
    vec![ProviderConfig::default_google2()]
}

/// Complete runtime configuration synchronized to the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RuntimeConfig {
    /// Ordered list of configured translation providers.
    #[serde(default = "default_providers")]
    pub providers: Vec<ProviderConfig>,
    /// Language pair and skipping settings.
    pub languages: LanguagesConfig,
    /// HTTP proxy and timeout settings.
    pub network: NetworkConfig,
    /// Circuit breaker settings.
    pub circuit_breaker: CircuitBreakerConfig,
    /// Cache capacity and retention settings.
    pub cache: CacheConfig,
    /// Tree-sitter extraction settings.
    pub extract: ExtractConfig,
    /// Hover translation settings.
    pub hover: HoverConfig,
    /// Browse-mode viewport settings.
    pub browse: BrowseConfig,
    /// Edit-assist replacement and naming settings.
    pub edit_assist: EditAssistConfig,
    /// Markdown preview settings.
    pub markdown: MarkdownConfig,
    /// Glossary and term-protection settings.
    pub glossary: GlossaryConfig,
    /// Sidebar and history settings.
    pub sidebar: SidebarConfig,
    /// Daemon logging settings.
    pub logging: LoggingConfig,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            providers: default_providers(),
            languages: LanguagesConfig::default(),
            network: NetworkConfig::default(),
            circuit_breaker: CircuitBreakerConfig::default(),
            cache: CacheConfig::default(),
            extract: ExtractConfig::default(),
            hover: HoverConfig::default(),
            browse: BrowseConfig::default(),
            edit_assist: EditAssistConfig::default(),
            markdown: MarkdownConfig::default(),
            glossary: GlossaryConfig::default(),
            sidebar: SidebarConfig::default(),
            logging: LoggingConfig::default(),
        }
    }
}
