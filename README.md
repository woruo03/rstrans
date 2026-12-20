# RsTrans

**English** | [简体中文](./README-CN.md)

A VS Code code translation extension backed by a Rust daemon (`rstrans-daemon`) over NDJSON JSON-RPC 2.0.

## Architecture

- **`crates/rstrans-protocol`**: Shared JSON-RPC 2.0 envelopes, method constants, runtime configuration schema, error codes, and DTOs.
- **`crates/rstrans-cache`**: Two-tier translation cache (L1 in-memory LRU + L2 SQLite in WAL mode) with persistent history storage.
- **`crates/rstrans-engine`**: Four built-in providers (`google`, `bing`, `openaiCompatible`, `google2`), 6-layer anti-429 rate-limit protection, glossary and placeholder shielding, local language detection, and variable-name generation.
- **`crates/rstrans-extract`**: Document storage and extraction built around a thread-safe `DocStore` and UTF-16 `LineIndex`, with 10 tree-sitter grammars (Rust, TypeScript, TSX, JavaScript, Python, Go, C, C++, Java, Bash) plus a quote-aware fallback lexer covering 35+ additional languages. Handles adjacent line-comment merging, lossless write-back formatting, CJK-aware line reflow, and LSP hover Markdown cleanup.
- **`crates/rstrans-markdown`**: `pulldown-cmark` incremental block parser that shields code blocks, math, and raw HTML, diffs by block hash, and renders offline HTML.
- **`crates/rstrans-daemon`**: Async Tokio daemon speaking NDJSON JSON-RPC 2.0 over stdin/stdout, with logs written to `stderr` and forwarded via `rstrans/log`.
- **`extension/`**: TypeScript VS Code extension layer covering hover translation, global below-line comment contrast, edit assist, Markdown bilingual preview, a native dual-TreeView sidebar (`Providers` and `Quick Settings`), bilingual UI (`rstrans.uiLanguage` and `package.nls`), and a 5-group VS Code settings schema.

## Key Features

- **Hover Translation (`Alt+Shift+H`)**: Disabled by default; enable on demand. Translates selections, code comments, non-trivial string literals, LSP hover prose, and diagnostics. Supports `replace`, `appendBelow`, and `prependAbove` display modes; LSP and diagnostic translations always appear below the original content.
- **Global Comment Contrast (`Alt+Shift+Z`)**: Persistent global toggle (`rstrans.browse.enabled`) that applies automatically as you open or switch between supported files. Translates viewport comments lazily with CJK-aware wrapping, preserves original comment markers (`//`, `*`, `/**`, etc.), and supports three display modes via `rstrans.browse.displayMode` (or Quick Settings): `belowLine` (native CodeLens below line with indent padding, default), `belowLineRaw` (native CodeLens without indent padding), and `inlineEnd` (inline end-of-line Decoration that scrolls horizontally with code).
- **Native Sidebar**: Two collapsible native TreeView panels in the Activity Bar:
  - **Translation Providers**: Runs a silent connectivity check on startup for enabled, configured providers and shows real latency, cooldown, or error status; disabled or missing-key providers are labeled directly without sending requests. Inline hover actions configure keys, remove, enable/disable, and reorder providers; expanded rows let you edit models and endpoints / Base URLs. Displays a native view badge when all enabled providers are unavailable.
  - **Quick Settings**: Organizes common options into three collapsible groups (`Core Toggles`, `Hover Scope` collapsed by default, and `Language & Display`). Click a toggle row to flip it, and click small enum items (`Hover Display Mode`, `Markdown Preview Mode`, `UI Language`) to cycle directly to the next value. Title-bar buttons open settings, clear cache, restart the daemon, and show logs.
- **Bilingual UI**: Manifest and setting descriptions follow VS Code's display language via `package.nls.json` and `package.nls.zh-cn.json`; runtime UI strings can switch between `auto`, `zh-CN`, and `en` from the sidebar or `rstrans.uiLanguage`.
- **Edit Assist (`Alt+Shift+T` / `Alt+Shift+N`)**: Bidirectional inline translation replacement (`target <-> secondary`) preserving indentation and comment prefixes, plus English variable-name generation (`camelCase`, `PascalCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case`).
- **Incremental Markdown Preview**: Toggles between bilingual and translation-only views, re-translating only modified blocks while leaving code blocks, LaTeX math, and raw HTML untouched.
- **Project Glossary**: Loads `<workspace_root>/.vscode/.rstrans-glossary.json` by default (with fallback to `<workspace_root>/.rstrans-glossary.json`; precedence: `settings.json` > `.vscode/.rstrans-glossary.json` > workspace root), merges `doNotTranslate` and `terms`, and reloads automatically on save.
- **6-Layer Anti-429 Protection**: Local noise and target-language skipping, Cache-Before-Circuit, single-flight deduplication, per-provider concurrency bulkhead with a cancellable token bucket, a 3-state circuit breaker (`Closed` / `Open` / `HalfOpen`) with single-probe recovery and jittered exponential backoff, and ordered failover across enabled providers.

## Supported Languages & File Types

Comment and string extraction runs inside `rstrans-extract` in two tiers:

### Tier 1 — Tree-sitter AST (10 Grammars, Exact Syntax Parsing)

| Language | VS Code Language IDs | Common File Extensions |
| --- | --- | --- |
| Rust | `rust`, `rs` | `.rs` |
| TypeScript | `typescript`, `ts` | `.ts`, `.mts`, `.cts` |
| TSX | `typescriptreact`, `tsx` | `.tsx` |
| JavaScript / JSX | `javascript`, `js`, `javascriptreact`, `jsx`, `mjs`, `cjs` | `.js`, `.jsx`, `.mjs`, `.cjs` |
| Python | `python`, `py` | `.py`, `.pyw`, `.pyi` |
| Go | `go`, `golang` | `.go` |
| C | `c` | `.c` |
| C++ | `cpp`, `c++`, `cc`, `cxx`, `hpp`, `h` | `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h` |
| Java | `java` | `.java` |
| Bash / Shell | `shellscript`, `bash`, `sh`, `zsh` | `.sh`, `.bash`, `.zsh` |

### Tier 2 — Quote-Aware Fallback Lexer

| Comment Style | Languages / Language IDs | Common File Extensions |
| --- | --- | --- |
| C-style (`//`, `/* */`, doc) | C# (`csharp`/`cs`), Kotlin (`kotlin`/`kt`), Scala (`scala`), Swift (`swift`, nested `/* */`), Dart (`dart`), Groovy (`groovy`), SCSS, Less, JSONC (plus default fallback for unrecognized C-style languages) | `.cs`, `.kt`, `.kts`, `.scala`, `.sc`, `.swift`, `.dart`, `.groovy`, `.gradle`, `.scss`, `.less`, `.jsonc` |
| PHP (`//`, `#`, `/* */`) | PHP (`php`) | `.php` |
| CSS (`/* */`) | CSS (`css`) | `.css` |
| Hash (`#`) | Ruby (`ruby`/`rb`), Perl (`perl`/`pl`), R (`r`), Elixir (`elixir`/`ex`), Julia (`julia`), YAML (`yaml`/`yml`), TOML (`toml`), Makefile (`makefile`), Dockerfile (`dockerfile`), CMake (`cmake`), Nix (`nix`), GraphQL (`graphql`), PowerShell (`powershell`/`ps1`, `<# #>`), Terraform/HCL (`terraform`/`hcl`, also `//`, `/* */`) | `.rb`, `.pl`, `.r`, `.ex`, `.exs`, `.jl`, `.yml`, `.yaml`, `.toml`, `Makefile`, `Dockerfile`, `.cmake`, `.nix`, `.graphql`, `.ps1`, `.tf`, `.hcl` |
| INI / Properties (`;`, `#`) | INI (`ini`), Properties (`properties`) | `.ini`, `.cfg`, `.properties` |
| Double-dash (`--`) | SQL (`sql`, `/* */`), Lua (`lua`, `--[[ ]]`), Haskell (`haskell`/`hs`, `{- -}`), Elm (`elm`, `{- -}`) | `.sql`, `.lua`, `.hs`, `.elm` |
| Semicolon (`;;`, `;`) | Lisp (`lisp`), Scheme (`scheme`), Emacs Lisp (`elisp`, `#\| \|#`), Clojure (`clojure`/`clj`), Assembly (`asm`, `nasm`) | `.lisp`, `.scm`, `.el`, `.clj`, `.asm`, `.s` |
| Percent (`%%`, `%`) | LaTeX (`latex`/`tex`), MATLAB (`matlab`), Erlang (`erlang`), Prolog (`prolog`) | `.tex`, `.m`, `.erl`, `.pl` |
| HTML / XML (`<!-- -->`) | HTML (`html`), XML (`xml`), SVG (`svg`), Vue (`vue`), Svelte (`svelte`), Markdown (`markdown`/`md`) | `.html`, `.xml`, `.svg`, `.vue`, `.svelte`, `.md` |

### Dedicated Markdown Bilingual Preview

- **Markdown** (`markdown`, `.md`): Incremental side-by-side bilingual and translation-only preview preserving code blocks, LaTeX math, and inline HTML.

## Configuration (`settings.json`)

Providers are configured as an ordered array in `rstrans.providers`, defaulting to the free keyless `google` endpoint. For `google2`, `deepseek`, or custom OpenAI-compatible endpoints, store API keys via the sidebar (`SecretStorage`) or reference an environment variable with `apiKeyEnv`; plaintext keys are never written to `settings.json`:

```json
{
    "rstrans.uiLanguage": "auto",
    "rstrans.providers": [
        {
            "id": "google",
            "type": "google",
            "enabled": true
        }
    ],
    "rstrans.languages.source": "auto",
    "rstrans.languages.target": "en",
    "rstrans.languages.secondary": "zh-CN",
    "rstrans.languages.skipIfTargetLang": true,
    "rstrans.browse.enabled": false,
    "rstrans.browse.displayMode": "belowLine",
    "rstrans.hover.enabled": false,
    "rstrans.hover.contentMode": "replace",
    "rstrans.markdown.defaultViewMode": "bilingual",
    "rstrans.cache.enabled": true,
    "rstrans.glossary.doNotTranslate": [],
    "rstrans.glossary.terms": {}
}
```

Optional workspace glossary file (default `.vscode/.rstrans-glossary.json`; also supports `<workspace_root>/.rstrans-glossary.json`):

```json
{
    "doNotTranslate": ["RsTrans", "Tokio"],
    "terms": {
        "daemon": "background service"
    }
}
```

## Notes

- **Below-line font, size, and indentation alignment**: Global below-line contrast uses VS Code's native CodeLens rendering. By default, VS Code leaves `editor.codeLensFontFamily` empty (falling back to a proportional UI sans-serif font) and sets `editor.codeLensFontSize` to `0` (90% of `editor.fontSize`), which makes translations appear slightly smaller and causes indentation padding above blank lines or closing braces to look slightly narrower than editor columns. Add these two lines to your VS Code `settings.json` so below-line translations match your editor font and align cleanly:

```jsonc
{
    "editor.codeLensFontFamily": "<your current editor.fontFamily>",
    "editor.codeLensFontSize": 14 // match your current editor.fontSize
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
