# RsTrans

**English** | [简体中文](./README-CN.md)

VS Code code translation extension backed by a Rust NDJSON JSON-RPC daemon (`rstrans-daemon`).

## Architecture

- **`crates/rstrans-protocol`**: Shared JSON-RPC 2.0 envelopes, method constants, runtime configuration schema, error codes, and DTOs.
- **`crates/rstrans-cache`**: Two-tier translation cache (L1 in-memory LRU + L2 SQLite with WAL mode) and persistent translation history store.
- **`crates/rstrans-engine`**: 4 translation providers (`google2`, `google`, `bing`, `openaiCompatible`), 6-layer anti-429 protection (see below), glossary and placeholder shielding, local language detection, and variable-name generation.
- **`crates/rstrans-extract`**: Document storage and extraction built around a thread-safe `DocStore`, UTF-16 `LineIndex`, and 9 tree-sitter grammars (Rust, TypeScript/TSX, JavaScript, Python, Go, C, C++, Java, Bash) with a fallback lexer; also handles adjacent line-comment merging, lossless write-back formatting, CJK-aware line reflow, and LSP hover Markdown cleanup.
- **`crates/rstrans-markdown`**: `pulldown-cmark` incremental block parser with math/code/HTML shielding, block-hash diffing, and safe offline HTML rendering.
- **`crates/rstrans-daemon`**: Async Tokio daemon speaking NDJSON JSON-RPC 2.0 over stdin/stdout, with logs written strictly to `stderr` and `rstrans/log` notifications.
- **`extension/`**: Thin TypeScript VS Code extension layer covering hover translation, below-line comment contrast, edit assist (replace and variable naming), Markdown bilingual preview, sidebar quick translate and history, bilingual UI (`rstrans.uiLanguage` and `package.nls`), a Control Center and status bar health indicator, and the full `settings.json` schema.

## Key Features

- **Hover Translation**: Translates explicit selections, comments, meaningful string literals, LSP hover prose, and diagnostics. Supports `replace` and `appendBelow` display modes; LSP and diagnostic hovers always append below so the original documentation stays readable.
- **Comment Below-Line Contrast Mode**: Extracts comments in the active viewport (with configurable prefetch buffer lines), applies CJK-aware line reflow, and renders translations directly beneath each comment line via CodeLens.
- **Unified Status Bar & Control Center**: A compact bottom-right status item (e.g., `EN · G2`) shows a Markdown health tooltip on hover and opens a QuickPick Control Center (`RsTrans: Open Control Center`) for feature toggles, target and UI language switching, provider management, and maintenance.
- **Bilingual UI & Manifest**: Follows VS Code's display language automatically via `package.nls.json` and `package.nls.zh-cn.json`, and lets you switch the runtime UI language (`auto`, `en`, `zh-CN`) through `rstrans.uiLanguage` or the Control Center.
- **Edit Assist**: Bidirectional inline replacement (`target <-> secondary`) that preserves comment prefixes and indentation, plus English variable-name generation (`camelCase`, `PascalCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case`).
- **Incremental Markdown Preview**: Translates only changed prose blocks while keeping code blocks, LaTeX math, and raw HTML untouched.
- **Project Glossary**: Automatically loads an optional `<workspace_root>/.rstrans-glossary.json` (`doNotTranslate` and `terms`) and merges it with user settings.
- **Sidebar Quick Translate & History**: Direct text translation with searchable persistent SQLite history.
- **6-Layer Anti-429 Protection**: Local skipping for noise and target-language text, Cache-Before-Circuit, single-flight deduplication, per-provider concurrency bulkhead with a cancellable token bucket, a 3-state circuit breaker (`Closed` / `Open` / `HalfOpen`) with a single-probe `HalfOpen` state and jittered exponential backoff, and ordered failover across enabled providers.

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
