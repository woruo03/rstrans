# RsTrans (VS Code Extension)

**English** | [简体中文](https://github.com/woruo03/rstrans/blob/main/README-CN.md)

A VS Code code translation extension backed by a Rust daemon (`rstrans-daemon`).

## Key Features

- **Hover Translation (`Alt+Shift+H`)**: Disabled by default; enable on demand. Translates comments, string literals, selections, LSP hover prose, and diagnostics with `replace`, `appendBelow`, and `prependAbove` display modes.
- **Global Comment Contrast (`Alt+Shift+Z`)**: Persistent global toggle (`rstrans.browse.enabled`) that stays active across files, lazily translating viewport comments while preserving comment prefixes (`//`, `*`, `/**`, etc.), with three display modes (`rstrans.browse.displayMode`): `belowLine` (CodeLens with indent alignment), `belowLineRaw` (native CodeLens without padding), and `inlineEnd` (inline end-of-line decoration).
- **Native Dual-TreeView Sidebar**:
  - **Translation Providers**: Runs a silent startup connectivity check for enabled, configured providers, displays live latency/error/cooldown states, lets you configure keys, toggle, reorder, remove, or edit models/endpoints inline, and shows a view badge if all enabled providers fail.
  - **Quick Settings**: Groups toggles and preferences into three collapsible sections (`Core Toggles`, `Hover Scope`, `Language & Display`) with single-click toggles and direct click-to-cycle mode switches.
- **Bilingual UI (`auto` / `en` / `zh-CN`)**: Manifest descriptions follow VS Code's language via `package.nls`, and runtime UI strings can be cycled in the sidebar or configured via `rstrans.uiLanguage`.
- **Edit Assist (`Alt+Shift+T` / `Alt+Shift+N`)**: Bidirectional translation replacement (preserving indentation and comment prefixes) and English variable-name generation (`camelCase` / `PascalCase` / `snake_case` / `SCREAMING_SNAKE_CASE` / `kebab-case`).
- **Markdown Bilingual Preview**: Offline preview with bilingual / translation-only toggle, incremental block updates, and scroll sync.
- **Dynamic Provider Chain & Circuit Breaker**: Built-in `Google` (`google`, default keyless endpoint), `Bing` (`bing`), `OpenAI-Compatible` (DeepSeek / custom LLM), and `Google2` (`google2`, requires an explicit API key via `SecretStorage` or `apiKeyEnv`). Plaintext keys are never written to `settings.json`.

## Supported Languages & File Types

- **Tree-sitter AST (10 grammars)**: Rust (`.rs`), TypeScript (`.ts`, `.mts`, `.cts`), TSX (`.tsx`), JavaScript/JSX (`.js`, `.jsx`, `.mjs`, `.cjs`), Python (`.py`, `.pyw`, `.pyi`), Go (`.go`), C (`.c`), C++ (`.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h`), Java (`.java`), Bash/Shell (`.sh`, `.bash`, `.zsh`).
- **Quote-aware fallback lexer (35+ languages)**:
  - C-style (`//`, `/* */`): C# (`.cs`), Kotlin (`.kt`, `.kts`), Scala (`.scala`, `.sc`), Swift (`.swift`), Dart (`.dart`), Groovy (`.groovy`, `.gradle`), SCSS, Less, JSONC.
  - PHP (`.php`), CSS (`.css`).
  - Hash (`#`): Ruby, Perl, R, Elixir, Julia, YAML, TOML, Makefile, Dockerfile, CMake, Nix, GraphQL, PowerShell, Terraform/HCL.
  - INI / Properties (`.ini`, `.properties`).
  - Double-dash (`--`): SQL, Lua, Haskell, Elm.
  - Semicolon (`;`): Lisp, Scheme, Emacs Lisp, Clojure, Assembly.
  - Percent (`%`): LaTeX (`.tex`), MATLAB, Erlang, Prolog.
  - HTML / XML (`<!-- -->`): HTML, XML, SVG, Vue, Svelte, Markdown.
- **Markdown Bilingual Preview**: `.md` files.

## Configuration

Settings live under `rstrans.*` in VS Code `settings.json` across 5 groups (`General`, `Providers & Network`, `Browse & Hover`, `Editor & Markdown`, `Advanced & Maintenance`). By default, a single keyless `google` provider is enabled:

```json
{
  "rstrans.uiLanguage": "auto",
  "rstrans.languages.target": "en",
  "rstrans.languages.secondary": "zh-CN",
  "rstrans.browse.enabled": false,
  "rstrans.browse.displayMode": "belowLine",
  "rstrans.providers": [
    {
      "id": "google",
      "type": "google",
      "enabled": true
    }
  ]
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

- **Below-line font, size, and indentation alignment**: Global below-line contrast uses VS Code's native CodeLens rendering. By default, VS Code leaves `editor.codeLensFontFamily` empty (proportional UI font) and `editor.codeLensFontSize` at `0` (90% of `editor.fontSize`). Set both to match your editor in `settings.json` for identical font, size, and column alignment:

```jsonc
{
  "editor.codeLensFontFamily": "<your current editor.fontFamily>",
  "editor.codeLensFontSize": 14 // match your current editor.fontSize
}
```
