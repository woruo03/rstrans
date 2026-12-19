# RsTrans

**English** | [简体中文](./README-CN.md)

High-performance VS Code code translation extension powered by a Rust NDJSON JSON-RPC daemon (`rstrans-daemon`).

## Architecture

- **`crates/rstrans-protocol`**: Shared JSON-RPC 2.0 envelopes, method constants, runtime configuration schema, error codes, and DTOs.
- **`crates/rstrans-cache`**: Two-tier translation cache (L1 in-memory LRU + L2 SQLite with WAL mode) and persistent translation history store.
- **`crates/rstrans-engine`**: 4 translation providers (`google2`, `google`, `bing`, `openaiCompatible`), 6-layer anti-429 protection (noise/target-lang skip, Cache-Before-Circuit, single-flight dedup, bulkhead + token bucket, 3-state circuit breaker with single-probe `HalfOpen`, ordered provider failover), glossary & placeholder shielding, local language detection, and variable-name generation.
- **`crates/rstrans-extract`**: Thread-safe `DocStore`, UTF-16 `LineIndex`, 9 tree-sitter grammars (Rust, TypeScript/TSX, JavaScript, Python, Go, C, C++, Java, Bash) with fallback lexer, adjacent line-comment merging, lossless write-back formatting, CJK-aware line reflow, and LSP hover Markdown cleaner.
- **`crates/rstrans-markdown`**: `pulldown-cmark` incremental block parser with math/code/HTML shielding, block-hash diffing, and safe offline HTML rendering.
- **`crates/rstrans-daemon`**: Async Tokio daemon communicating over stdin/stdout NDJSON JSON-RPC 2.0 (logs strictly on `stderr` + `rstrans/log` notifications).
- **`extension/`**: Thin TypeScript VS Code extension shell providing Hover translation, Below-line comment contrast mode, Edit Assist (replace & variable naming), Markdown bilingual preview, Sidebar quick translate & history, bilingual UI localization (`rstrans.uiLanguage` + `package.nls`), a unified Control Center & compact status bar health indicator, and full `settings.json` schema.

## Key Features

- **Hover Translation**: Translates explicit selections, comments, meaningful string literals, LSP hover prose, and diagnostics. Supports `replace` and `appendBelow` display modes (LSP/diagnostic hovers always append below so original documentation stays readable).
- **Comment Below-Line Contrast Mode**: Viewport-scoped comment extraction with configurable prefetch buffer lines and CJK-aware reflow rendered directly underneath each comment line via CodeLens.
- **Unified Status Bar & Control Center**: Single compact bottom-right status item (e.g. `EN · G2`) with structured Markdown health tooltip and a QuickPick Control Center (`RsTrans: Open Control Center`) for toggles, language switching, UI language switching, engine management, and maintenance.
- **Bilingual UI & Manifest**: Follows VS Code display language automatically via `package.nls.json` / `package.nls.zh-cn.json`, and supports runtime UI switching between `auto`, `en`, and `zh-CN` via `rstrans.uiLanguage` or the Control Center.
- **Edit Assist**: Smart bidirectional inline replacement (`target <-> secondary`) preserving comment prefixes and indentation, plus English variable-name generation (`camelCase`, `PascalCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case`).
- **Incremental Markdown Preview**: Translates only changed prose blocks while keeping code blocks, LaTeX math, and raw HTML untouched.
- **Project Glossary**: Automatically loads and merges optional `<workspace_root>/.rstrans-glossary.json` (`doNotTranslate` and `terms`) alongside user settings.
- **Sidebar Quick Translate & History**: Direct text translation with searchable persistent SQLite history.
- **6-Layer Anti-429 Protection**: Local target-language skipping, Cache-Before-Circuit, single-flight deduplication, per-provider concurrency bulkhead + cancellable token bucket, 3-state circuit breaker (`Closed` / `Open` / `HalfOpen`) with jittered exponential backoff, and ordered failover across enabled providers.

## Configuration (`settings.json`)

Providers are configured dynamically as an ordered array in `rstrans.providers` (defaulting to a single built-in `google2` provider):

```json
{
    "rstrans.uiLanguage": "auto",
    "rstrans.providers": [
        {
            "id": "google2",
            "type": "google2",
            "enabled": true
        }
    ],
    "rstrans.languages.source": "auto",
    "rstrans.languages.target": "en",
    "rstrans.languages.secondary": "zh-CN",
    "rstrans.languages.skipIfTargetLang": true,
    "rstrans.hover.enabled": false,
    "rstrans.hover.contentMode": "replace",
    "rstrans.markdown.defaultViewMode": "bilingual",
    "rstrans.cache.enabled": true,
    "rstrans.glossary.doNotTranslate": [],
    "rstrans.glossary.terms": {}
}
```

Optional workspace glossary file (`.rstrans-glossary.json`):

```json
{
    "doNotTranslate": ["RsTrans", "Tokio"],
    "terms": {
        "daemon": "background service"
    }
}
```

## Build, Test & Package

```bash
# Rust checks and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace

# Extension checks and E2E against the compiled daemon
pnpm --dir extension run typecheck
pnpm --dir extension run test:unit
pnpm --dir extension run build
pnpm --dir extension run build:prod
pnpm --dir extension run test:e2e

# Package platform VSIX (outputs dist/rstrans-<target>.vsix)
./scripts/package-vsix.sh
```
