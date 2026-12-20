# RsTrans

[English](./README.md) | **简体中文**

RsTrans 是一个 VS Code 代码翻译扩展。后端是 Rust 守护进程（`rstrans-daemon`），通过 NDJSON JSON-RPC 2.0 与扩展通信。

## 架构

- **`crates/rstrans-protocol`**：共享的 JSON-RPC 2.0 报文定义、方法常量、运行时配置 Schema、错误码和 DTO。
- **`crates/rstrans-cache`**：两层翻译缓存（L1 内存 LRU + L2 WAL 模式 SQLite），并持久化保存翻译记录。
- **`crates/rstrans-engine`**：内置 4 种翻译引擎（`google`、`bing`、`openaiCompatible`、`google2`），并负责 6 层防 429 限流、术语表与占位符保护、本地语言检测和英文变量名生成。
- **`crates/rstrans-extract`**：文档同步与内容提取层，核心是线程安全的 `DocStore` 和 UTF-16 `LineIndex`。内置 10 种 tree-sitter 语法（Rust、TypeScript、TSX、JavaScript、Python、Go、C、C++、Java、Bash），另有引号感知的回退词法分析器，覆盖另外 35+ 种语言。这一层还负责相邻行注释合并、无损写回格式化、CJK 换行和 LSP 悬停 Markdown 清理。
- **`crates/rstrans-markdown`**：基于 `pulldown-cmark` 的增量块解析器，跳过代码块、公式和原生 HTML，按块哈希做增量 diff，并离线渲染 HTML。
- **`crates/rstrans-daemon`**：基于 Tokio 的异步守护进程，通过 stdin/stdout 收发 NDJSON JSON-RPC 2.0 消息。日志写入 `stderr`，同时以 `rstrans/log` 通知转发给扩展。
- **`extension/`**：TypeScript 扩展层，负责悬停翻译、全局注释下行对照、编辑辅助、Markdown 双语预览、原生双 TreeView 侧边栏（`翻译引擎`与`快捷设置`）、中英双语界面（`rstrans.uiLanguage` 与 `package.nls`）以及 5 组 VS Code 设置项。

## 核心功能

- **悬停翻译（`Alt+Shift+H`）**：默认关闭，需要时再开启。可翻译选中文本、代码注释、非平凡字符串字面量，以及 LSP 文档说明和报错诊断。排版有 `replace`（仅译文）、`appendBelow`（原文 + 下方译文）和 `prependAbove`（原文 + 上方译文）三种；LSP 与诊断的译文始终显示在原文下方。
- **全局注释对照（`Alt+Shift+Z`）**：开关状态（`rstrans.browse.enabled`）全局保存，切换到或新打开支持的文件时自动生效。按当前视口懒加载翻译，适配 CJK 换行，并保留 `//`、`*`、`/**` 等原注释前缀。显示模式有三种，可在 `rstrans.browse.displayMode` 或侧边栏「快捷设置」中切换：`belowLine`（正下方原生 CodeLens，补齐缩进，默认）、`belowLineRaw`（正下方纯原生 CodeLens，不补齐缩进）、`inlineEnd`（行尾内联 Decoration，跟随代码缩进与横向滚动）。
- **原生侧边栏管理**：左侧活动栏提供两个可折叠的原生 TreeView 面板：
  - **翻译引擎**：连接守护进程后，对已启用且密钥就绪的引擎静默检测一次连通性，并显示延迟、冷却或报错状态；已禁用或缺少密钥的引擎只做标注，不发送请求。悬停时出现的行内按钮用于配置密钥、删除、启停和调整优先级，展开节点可修改模型和端点 / Base URL。所有已启用引擎都不可用时，视图上会显示角标。
  - **快捷设置**：常用选项分为「核心开关」「悬停范围（默认折叠）」「语言与偏好」三组。点击开关项所在行即可切换；悬停显示模式、Markdown 预览模式和界面语言每点一次切到下一个值。标题栏有打开设置、清空缓存、重启守护进程和查看日志按钮。
- **中英双语界面**：扩展清单和设置说明通过 `package.nls.json` / `package.nls.zh-cn.json` 跟随 VS Code 的显示语言；运行时的界面文字可在侧边栏或 `rstrans.uiLanguage` 中切换为 `auto`、`zh-CN` 或 `en`。
- **编辑辅助（`Alt+Shift+T` / `Alt+Shift+N`）**：在 `target <-> secondary` 之间双向原位翻译并替换，保留原有注释前缀和缩进；也可以根据选中文本生成英文变量名（`camelCase`、`PascalCase`、`snake_case`、`SCREAMING_SNAKE_CASE`、`kebab-case`）。
- **增量 Markdown 预览**：可在双语对照和仅译文之间切换，只重新翻译改动过的文本块；代码块、LaTeX 公式和原生 HTML 保持不变。
- **项目术语表**：默认读取工作区的 `.vscode/.rstrans-glossary.json`，也兼容根目录下的 `.rstrans-glossary.json`；同名条目的优先级为 `settings.json` > `.vscode/.rstrans-glossary.json` > 根目录。文件中的 `doNotTranslate` 和 `terms` 会被合并，保存后自动重新加载。
- **6 层防 429 保护**：请求依次经过：本地跳过噪声和已是目标语言的文本、Cache-Before-Circuit、单飞去重、按引擎隔离的并发舱壁与可取消令牌桶、三态熔断器（`Closed` / `Open` / `HalfOpen`，`HalfOpen` 阶段同一时间只放行一个探针请求，配合抖动指数退避），最后按引擎列表顺序在已启用的引擎之间自动降级。

## 支持翻译注释的语言与文件类型

`rstrans-extract` 分两级提取代码中的注释和字符串：

### 第一级：Tree-sitter AST 精确语法解析（10 种语法）

| 语言 | VS Code 语言 ID | 常见文件扩展名 |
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

### 第二级：引号感知回退词法分析器

| 注释语法家族 | 支持的语言 / 语言 ID | 常见文件扩展名 |
| --- | --- | --- |
| C 风格（`//`、`/* */`、文档注释） | C# (`csharp`/`cs`)、Kotlin (`kotlin`/`kt`)、Scala (`scala`)、Swift (`swift`，支持嵌套 `/* */`)、Dart (`dart`)、Groovy (`groovy`)、SCSS、Less、JSONC（以及其他未显式列出的 C 风格语言默认回退） | `.cs`, `.kt`, `.kts`, `.scala`, `.sc`, `.swift`, `.dart`, `.groovy`, `.gradle`, `.scss`, `.less`, `.jsonc` |
| PHP（`//`、`#`、`/* */`） | PHP (`php`) | `.php` |
| CSS（`/* */`） | CSS (`css`) | `.css` |
| 井号注释（`#`） | Ruby (`ruby`/`rb`)、Perl (`perl`/`pl`)、R (`r`)、Elixir (`elixir`/`ex`)、Julia (`julia`)、YAML (`yaml`/`yml`)、TOML (`toml`)、Makefile (`makefile`)、Dockerfile (`dockerfile`)、CMake (`cmake`)、Nix (`nix`)、GraphQL (`graphql`)、PowerShell (`powershell`/`ps1`，支持 `<# #>`)、Terraform/HCL (`terraform`/`hcl`，同时支持 `//`、`/* */`) | `.rb`, `.pl`, `.r`, `.ex`, `.exs`, `.jl`, `.yml`, `.yaml`, `.toml`, `Makefile`, `Dockerfile`, `.cmake`, `.nix`, `.graphql`, `.ps1`, `.tf`, `.hcl` |
| INI / Properties（`;`、`#`） | INI (`ini`)、Properties (`properties`) | `.ini`, `.cfg`, `.properties` |
| 双短横线（`--`） | SQL (`sql`，支持 `/* */`)、Lua (`lua`，支持 `--[[ ]]`)、Haskell (`haskell`/`hs`，支持 `{- -}`)、Elm (`elm`，支持 `{- -}`) | `.sql`, `.lua`, `.hs`, `.elm` |
| 分号注释（`;;`、`;`） | Lisp (`lisp`)、Scheme (`scheme`)、Emacs Lisp (`elisp`，支持 `#\| \|#`)、Clojure (`clojure`/`clj`)、汇编 (`asm`, `nasm`) | `.lisp`, `.scm`, `.el`, `.clj`, `.asm`, `.s` |
| 百分号注释（`%%`、`%`） | LaTeX (`latex`/`tex`)、MATLAB (`matlab`)、Erlang (`erlang`)、Prolog (`prolog`) | `.tex`, `.m`, `.erl`, `.pl` |
| HTML / XML（`<!-- -->`） | HTML (`html`)、XML (`xml`)、SVG (`svg`)、Vue (`vue`)、Svelte (`svelte`)、Markdown (`markdown`/`md`) | `.html`, `.xml`, `.svg`, `.vue`, `.svelte`, `.md` |

### Markdown 双语预览

- **Markdown**（`markdown`，`.md`）：提供双语对照与仅译文增量预览，保护代码块、LaTeX 公式和内嵌 HTML。

## 配置（`settings.json`）

翻译引擎在 `rstrans.providers` 有序数组中配置，默认只启用免费且无需密钥的 `google`。使用 `google2`、`deepseek` 或其他 OpenAI 兼容接口时，可以在侧边栏「翻译引擎」视图中填写密钥（加密保存在 VS Code `SecretStorage` 中），也可以用 `apiKeyEnv` 指定环境变量。明文密钥不会写入 `settings.json`。配置示例：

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

工作区术语表文件是可选的，默认路径为 `.vscode/.rstrans-glossary.json`，也兼容工作区根目录下的 `.rstrans-glossary.json`：

```json
{
    "doNotTranslate": ["RsTrans", "Tokio"],
    "terms": {
        "daemon": "守护进程"
    }
}
```

## 注意事项

- **下行对照字体、字号与缩进对齐**：全局注释下行对照用 VS Code 原生 CodeLens 渲染。VS Code 默认将 `editor.codeLensFontFamily` 留空（回退为界面的无衬线比例字体），并将 `editor.codeLensFontSize` 设为 `0`（即 `editor.fontSize` 的 90%）。因此译文字号偏小，在空行或 `}` 上方补齐缩进时，宽度也与代码区不完全一致。建议在 VS Code 的 `settings.json` 中把这两项设成与代码编辑器一致：

```jsonc
{
    "editor.codeLensFontFamily": "填你当前的 editor.fontFamily",
    "editor.codeLensFontSize": 14 // 改成你当前的 editor.fontSize
}
```

## 构建、测试与打包

```bash
# Rust 检查与测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace

# 扩展检查与针对已编译守护进程的 E2E 测试
pnpm --dir extension run typecheck
pnpm --dir extension run test:unit
pnpm --dir extension run build
pnpm --dir extension run build:prod
pnpm --dir extension run test:e2e

# 打包当前平台 VSIX（输出 dist/rstrans-<target>.vsix）
./scripts/package-vsix.sh
```
