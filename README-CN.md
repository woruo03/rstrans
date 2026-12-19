# RsTrans

[English](./README.md) | **简体中文**

由 Rust NDJSON JSON-RPC 守护进程（`rstrans-daemon`）驱动的高性能 VS Code 代码翻译扩展。

## 架构

- **`crates/rstrans-protocol`**：共享的 JSON-RPC 2.0 报文封装、方法常量、运行时配置 Schema、错误码与 DTO。
- **`crates/rstrans-cache`**：双层翻译缓存（L1 内存 LRU + L2 SQLite WAL 模式）与持久化翻译历史存储。
- **`crates/rstrans-engine`**：4 种翻译引擎（`google2`、`google`、`bing`、`openaiCompatible`）、6 层防 429 保护（噪声/目标语言本地跳过、Cache-Before-Circuit、单飞去重、舱壁隔离 + 令牌桶、带单探针 `HalfOpen` 的三态熔断器、按序降级）、术语表与占位符保护、本地语言检测与变量名生成。
- **`crates/rstrans-extract`**：线程安全 `DocStore`、UTF-16 `LineIndex`、9 种 tree-sitter 语法（Rust、TypeScript/TSX、JavaScript、Python、Go、C、C++、Java、Bash）与回退词法器、相邻行注释合并、无损写回格式化、CJK 感知自动换行以及 LSP 悬停 Markdown 清洗。
- **`crates/rstrans-markdown`**：基于 `pulldown-cmark` 的增量块解析器，支持公式/代码/HTML 保护、块哈希 diff 与安全离线 HTML 渲染。
- **`crates/rstrans-daemon`**：基于 Tokio 的异步守护进程，通过 stdin/stdout 进行 NDJSON JSON-RPC 2.0 通信（日志严格输出到 `stderr` 与 `rstrans/log` 通知）。
- **`extension/`**：轻量化 TypeScript VS Code 扩展外壳，提供悬停翻译、注释下行对照模式、编辑辅助（替换与变量命名）、Markdown 双语预览、侧边栏快译与历史、中英双语界面（`rstrans.uiLanguage` + `package.nls`）、统一控制中心、精简状态栏健康指示器与完整的 `settings.json` Schema。

## 核心功能

- **悬停翻译**：翻译选中文本、注释、有意义的字符串字面量、LSP 文档说明与诊断信息。支持 `replace` 和 `appendBelow` 两种显示模式（LSP/诊断悬停始终追加在下方以保留原文可读性）。
- **注释下行对照模式**：按视口范围懒加载提取注释，支持预取缓冲行与 CJK 感知换行，通过 CodeLens 直接在对应注释正下方展示译文。
- **统一状态栏与控制中心**：右下角精简显示目标语言与当前引擎（如 `中 · G2` / `EN · G2`），悬停显示结构化 Markdown 健康卡片；点击打开控制中心（`RsTrans: 打开控制中心`）快速切换开关、目标语言、界面语言、引擎管理与维护操作。
- **中英双语界面与清单**：通过 `package.nls.json` / `package.nls.zh-cn.json` 自动跟随 VS Code 显示语言，同时支持通过 `rstrans.uiLanguage` 设置项或控制中心实时切换运行期界面语言（`auto` / `en` / `zh-CN`）。
- **编辑辅助**：智能双向原位替换（`target <-> secondary`），保留注释前缀与缩进；支持英文变量名生成（`camelCase`、`PascalCase`、`snake_case`、`SCREAMING_SNAKE_CASE`、`kebab-case`）。
- **增量 Markdown 预览**：仅翻译发生变更的文本块，代码块、LaTeX 公式与原生 HTML 原样保留。
- **项目术语表**：自动加载并合并可选的 `<workspace_root>/.rstrans-glossary.json`（`doNotTranslate` 与 `terms`）以及用户设置。
- **侧边栏快译与历史**：直接输入文本翻译，并支持可搜索的持久化 SQLite 历史记录。
- **6 层防 429 保护**：本地目标语言跳过、Cache-Before-Circuit、单飞去重、每引擎并发舱壁 + 可取消令牌桶、带抖动指数退避的三态熔断器（`Closed` / `Open` / `HalfOpen`）以及按优先级顺序降级。

## 配置（`settings.json`）

翻译引擎在 `rstrans.providers` 中以有序数组动态配置（默认仅启用单个内置 `google2` 引擎）：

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
