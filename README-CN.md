# RsTrans

[English](./README.md) | **简体中文**

VS Code 代码翻译扩展，后端由 Rust 守护进程（`rstrans-daemon`）实现，通过 NDJSON JSON-RPC 通信。

## 架构

- **`crates/rstrans-protocol`**：共享的 JSON-RPC 2.0 报文封装、方法常量、运行时配置 Schema、错误码与 DTO。
- **`crates/rstrans-cache`**：双层翻译缓存（L1 内存 LRU + L2 WAL 模式 SQLite），并持久化保存翻译历史。
- **`crates/rstrans-engine`**：内置 4 种翻译引擎（`google2`、`google`、`bing`、`openaiCompatible`），实现 6 层防 429 保护（详见下文）、术语表与占位符保护、本地语言检测及变量名生成。
- **`crates/rstrans-extract`**：负责文档管理与内容提取，包含线程安全的 `DocStore`、UTF-16 `LineIndex`，以及支持 9 种语言（Rust、TypeScript/TSX、JavaScript、Python、Go、C、C++、Java、Bash）的 tree-sitter 解析器与回退词法分析器；同时处理相邻行注释合并、无损写回格式化、适配 CJK 的自动换行与 LSP 悬停 Markdown 清理。
- **`crates/rstrans-markdown`**：基于 `pulldown-cmark` 的增量块解析器，支持公式、代码与 HTML 保护、块哈希 diff，以及安全的离线 HTML 渲染。
- **`crates/rstrans-daemon`**：基于 Tokio 的异步守护进程，通过 stdin/stdout 以 NDJSON JSON-RPC 2.0 通信，日志严格输出到 `stderr` 与 `rstrans/log` 通知。
- **`extension/`**：轻量的 TypeScript 扩展层，负责与 VS Code 集成，包含悬停翻译、注释下行对照模式、编辑辅助（替换与变量命名）、Markdown 双语预览、侧边栏快译与历史、中英双语界面（`rstrans.uiLanguage` 与 `package.nls`）、统一控制中心、状态栏健康提示，以及完整的 `settings.json` Schema。

## 核心功能

- **悬停翻译**：可翻译选中文本、注释、有实际意义的字符串字面量，以及 LSP 文档说明与诊断信息。支持 `replace` 和 `appendBelow` 两种显示模式；其中 LSP 与诊断悬停始终追加在原文下方，方便继续阅读原文。
- **注释下行对照模式**：按当前视口懒加载并提取注释，支持预取缓冲行与适配 CJK 的换行，通过 CodeLens 将译文直接显示在对应注释正下方。
- **统一状态栏与控制中心**：右下角状态栏以紧凑形式显示目标语言与当前引擎（如 `中 · G2` / `EN · G2`），悬停时以 Markdown 卡片展示健康状态；点击后打开控制中心（`RsTrans: 打开控制中心`），可快速开关功能、切换目标语言与界面语言，或进入引擎管理与维护操作。
- **中英双语界面与清单**：通过 `package.nls.json` 和 `package.nls.zh-cn.json` 自动跟随 VS Code 显示语言；运行期间也可以通过 `rstrans.uiLanguage` 或控制中心随时切换界面语言（`auto` / `en` / `zh-CN`）。
- **编辑辅助**：支持 `target <-> secondary` 双向原位替换，保留原有的注释前缀与缩进；同时支持生成英文变量名（`camelCase`、`PascalCase`、`snake_case`、`SCREAMING_SNAKE_CASE`、`kebab-case`）。
- **增量 Markdown 预览**：仅翻译发生变更的文本块；代码块、LaTeX 公式和原生 HTML 保持原样。
- **项目术语表**：如果工作区根目录存在可选的 `<workspace_root>/.rstrans-glossary.json`，会自动加载其中的 `doNotTranslate` 与 `terms`，并与用户设置合并。
- **侧边栏快译与历史**：可在侧边栏直接输入文本翻译，历史记录持久化保存在 SQLite 中并支持搜索。
- **6 层防 429 保护**：包含噪声与目标语言本地跳过、Cache-Before-Circuit、单飞去重、每引擎并发舱壁与可取消令牌桶、带单探针 `HalfOpen` 与抖动指数退避的三态熔断器（`Closed` / `Open` / `HalfOpen`），以及按优先级顺序降级。

## 配置（`settings.json`）

翻译引擎通过 `rstrans.providers` 以有序数组动态配置，默认仅启用内置的 `google2`：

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

可选的工作区术语表文件（`.rstrans-glossary.json`）：

```json
{
    "doNotTranslate": ["RsTrans", "Tokio"],
    "terms": {
        "daemon": "守护进程"
    }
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
