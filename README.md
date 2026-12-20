# RsTrans

**English** | [简体中文](./README-CN.md)

RsTrans is a VS Code code translation extension. Its backend is a Rust daemon (`rstrans-daemon`) that talks to the extension over NDJSON JSON-RPC 2.0.

## Architecture

- **`crates/rstrans-protocol`**: Shared JSON-RPC 2.0 envelopes, method constants, runtime configuration schema, error codes, and DTOs.
- **`crates/rstrans-cache`**: Two-tier translation cache (L1 in-memory LRU + L2 SQLite in WAL mode) with persistent translation history.
- **`crates/rstrans-engine`**: Four built-in translation providers (`google`, `bing`, `openaiCompatible`, `google2`), plus 6-layer anti-429 rate limiting, glossary and placeholder protection, local language detection, and English variable-name generation.
- **`crates/rstrans-extract`**: Document sync and extraction layer built around a thread-safe `DocStore` and UTF-16 `LineIndex`. Ships 10 tree-sitter grammars (Rust, TypeScript, TSX, JavaScript, Python, Go, C, C++, Java, Bash) plus a quote-aware fallback lexer covering 35+ additional languages. This layer also handles adjacent line-comment merging, lossless write-back formatting, CJK-aware line wrapping, and LSP hover Markdown cleanup.
- **`crates/rstrans-markdown`**: `pulldown-cmark`-based incremental block parser that skips code blocks, math, and raw HTML, diffs by block hash, and renders HTML offline.
- **`crates/rstrans-daemon`**: Async Tokio daemon that exchanges NDJSON JSON-RPC 2.0 messages over stdin/stdout. Logs go to `stderr` and are also forwarded to the extension through `rstrans/log` notifications.
- **`extension/`**: TypeScript extension layer responsible for hover translation, global below-line comment contrast, edit assist, Markdown bilingual preview, a native dual-TreeView sidebar (`Providers` and `Quick Settings`), bilingual UI (`rstrans.uiLanguage` and `package.nls`), and 5 groups of VS Code settings.

## Key Features

- **Hover Translation (`Alt+Shift+H`)**: Disabled by default; turn it on when needed. Translates selected text, code comments, non-trivial string literals, LSP hover docs, and diagnostics. Three layouts are available: `replace` (translation only), `appendBelow` (original + translation below), and `prependAbove` (original + translation above). LSP and diagnostic translations always appear below the original.
- **Global Comment Contrast (`Alt+Shift+Z`)**: The toggle state (`rstrans.browse.enabled`) is saved globally and takes effect automatically when you open or switch to a supported file. Translations load lazily for the current viewport, wrap correctly for CJK text, and keep original comment markers such as `//`, `*`, and `/**`. Three display modes can be switched in `rstrans.browse.displayMode` or the sidebar's Quick Settings: `belowLine` (native CodeLens directly below, with indent padding; default), `belowLineRaw` (plain native CodeLens directly below, no indent padding), and `inlineEnd` (inline Decoration at the end of the line that follows code indentation and horizontal scrolling).
- **Native Sidebar**: The Activity Bar provides two collapsible native TreeView panels:
  - **Providers**: After connecting to the daemon, runs one silent connectivity check against enabled providers whose keys are ready, and shows latency, cooldown, or error status; disabled providers and providers missing a key are only labeled, with no requests sent. Inline buttons that appear on hover configure keys, remove, enable/disable, and reorder providers; expanding a node lets you edit the model and endpoint / Base URL. When all enabled providers are unavailable, the view shows a badge.
  - **Quick Settings**: Common options are grouped into `Core Toggles`, `Hover Scope` (collapsed by default), and `Language & Display`. Click a toggle row to flip it; each click on `Hover Display Mode`, `Markdown Preview Mode`, or `UI Language` moves to the next value. The title bar has buttons to open settings, clear the cache, restart the daemon, and show logs.
- **Bilingual UI**: Manifest and setting descriptions follow VS Code's display language via `package.nls.json` / `package.nls.zh-cn.json`; runtime UI text can be switched to `auto`, `zh-CN`, or `en` from the sidebar or `rstrans.uiLanguage`.
- **Edit Assist (`Alt+Shift+T` / `Alt+Shift+N`)**: Bidirectional in-place translation between `target <-> secondary`, preserving comment prefixes and indentation; can also generate an English variable name from the selected text (`camelCase`, `PascalCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case`).
- **Incremental Markdown Preview**: Switches between bilingual and translation-only views and re-translates only changed blocks; code blocks, LaTeX math, and raw HTML stay untouched.
- **Project Glossary**: Loads `<workspace_root>/.vscode/.rstrans-glossary.json` by default and also supports `<workspace_root>/.rstrans-glossary.json`. For entries with the same name, precedence is `settings.json` > `.vscode/.rstrans-glossary.json` > workspace root. `doNotTranslate` and `terms` from these files are merged and reloaded automatically on save.
- **6-Layer Anti-429 Protection**: Requests pass through, in order: local skipping of noise and text already in the target language, Cache-Before-Circuit, single-flight deduplication, a per-provider concurrency bulkhead with a cancellable token bucket, a 3-state circuit breaker (`Closed` / `Open` / `HalfOpen`; `HalfOpen` lets only one probe through at a time, with jittered exponential backoff), and finally ordered failover across enabled providers following the provider list.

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

Providers are configured as an ordered array in `rstrans.providers`; by default only the free, keyless `google` provider is enabled. For `google2`, `deepseek`, or other OpenAI-compatible endpoints, enter the API key in the sidebar's Providers view (stored encrypted in VS Code `SecretStorage`), or point `apiKeyEnv` at an environment variable. Plaintext keys are never written to `settings.json`. Example configuration:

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

The workspace glossary file is optional. Its default path is `.vscode/.rstrans-glossary.json`, and `<workspace_root>/.rstrans-glossary.json` is also supported:

```json
{
    "doNotTranslate": ["RsTrans", "Tokio"],
    "terms": {
        "daemon": "background service"
    }
}
```

## Notes

- **Below-line font, size, and indentation alignment**: Global below-line contrast is rendered with VS Code's native CodeLens. By default, VS Code leaves `editor.codeLensFontFamily` empty (falling back to the proportional sans-serif UI font) and sets `editor.codeLensFontSize` to `0` (90% of `editor.fontSize`). As a result, translations look slightly small, and indent padding above blank lines or `}` does not quite match the width of the code area. Set these two options in your VS Code `settings.json` to match the code editor:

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
