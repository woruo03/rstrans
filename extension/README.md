# RsTrans (VS Code Extension)

**English** | [简体中文](https://github.com/woruo03/rstrans/blob/main/README-CN.md)

High-performance code translation VS Code extension powered by a Rust daemon (`rstrans-daemon`).

## Key Features

- **Hover Translation (`Alt+Shift+H`)**: Disabled by default; enable on demand. Translates comments, string literals, selections, LSP hover prose, and diagnostics.
- **Below-Line Comment Contrast (`Alt+Shift+Z`)**: Viewport-lazy comment extraction rendered directly beneath each original comment line via CodeLens, with automatic pause/resume during circuit-breaker cooldown and dual-theme editor title icons.
- **Unified Status Bar & Control Center**: Compact bottom-right status item (e.g. `EN · G2` or `中 · G2`) with a structured health tooltip and one-click Control Center (`RsTrans: Open Control Center`) for toggles, target language, UI language, provider management, and maintenance actions.
- **Bilingual UI (`auto` / `en` / `zh-CN`)**: Manifest descriptions follow VS Code's display language via `package.nls`, and runtime UI strings can be switched live via `rstrans.uiLanguage` or the Control Center.
- **Edit Assist (`Alt+Shift+T` / `Alt+Shift+N`)**: One-click bidirectional translation replacement (preserving indentation and comment prefixes) and English variable-name generation (`camelCase` / `PascalCase` / `snake_case` / `SCREAMING_SNAKE_CASE` / `kebab-case`).
- **Markdown Bilingual Preview**: Offline themed preview with bilingual / translation-only segmented toggle, incremental block updates, and bidirectional scroll sync.
- **Sidebar Quick Translate & History**: Clean quick-translate workbench with 9 target languages, auto-detection, language swap, cancelable requests, write-back to editor, copy, search, and clear history.
- **Dynamic Provider Chain & Circuit Breaker**: Built-in `Google2` (`google2`), `Google` (`google`), `Bing` (`bing`), and `OpenAI-Compatible` (including a DeepSeek preset). All settings live in VS Code `settings.json`; API keys are stored securely in VS Code `SecretStorage` (or env vars) and never written in plaintext.

## Commands

- `RsTrans: Open Control Center` (`rstrans.openControlCenter`)
- `RsTrans: Switch Target Language` (`rstrans.changeTargetLanguage`)
- `RsTrans: Switch UI Language` (`rstrans.changeUiLanguage`)
- `RsTrans: Toggle Hover Translation` (`Alt+Shift+H`)
- `RsTrans: Toggle Below-Line Comment Contrast` (`Alt+Shift+Z`)
- `RsTrans: Translate and Replace` (`Alt+Shift+T`)
- `RsTrans: Translate to Variable Name` (`Alt+Shift+N`)
- `RsTrans: Open Markdown Translation Preview`
- `RsTrans: Manage Translation Providers`
- `RsTrans: Test Translation Provider Connectivity`
- `RsTrans: Set API Key (SecretStorage)`
- `RsTrans: Clear API Key (SecretStorage)`
- `RsTrans: Reset Circuit Breakers`
- `RsTrans: Clear Translation Cache`
- `RsTrans: Clear Translation History`
- `RsTrans: Restart Daemon`
- `RsTrans: Open Settings`

## Configuration

All settings live under the `rstrans.*` namespace in VS Code `settings.json` (no separate `config.json` file). By default, a single `Google2` (`google2`) provider is enabled and target language defaults to `en` (with `secondary: "zh-CN"`). Supported provider types are `google2`, `google`, `bing`, and `openaiCompatible`:

```json
{
  "rstrans.uiLanguage": "auto",
  "rstrans.languages.target": "en",
  "rstrans.languages.secondary": "zh-CN",
  "rstrans.providers": [
    {
      "id": "google2",
      "type": "google2",
      "enabled": true
    }
  ]
}
```
