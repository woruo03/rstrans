# RsTrans (VS Code Extension)

由 Rust 守护进程 (`rstrans-daemon`) 驱动的高性能代码翻译 VS Code 插件。

## 主要功能

- **悬停翻译 (`Alt+Shift+H`)**：默认关闭，按需开启。支持注释、字符串、选区、LSP 文档悬停及诊断信息翻译。
- **注释下行对照 (`Alt+Shift+Z`)**：视口懒加载提取注释并借助 CodeLens 在每行注释正下方展示译文；内置熔断冷却自动暂停与恢复，编辑器右上角提供亮/暗双主题状态图标。
- **统一状态栏与控制中心**：右下角精简显示目标语言与当前引擎（如 `中 · G2`），悬停展示结构化健康状态，点击打开控制中心 (`rstrans.openControlCenter`) 快速切换功能、语言、引擎与维护操作。
- **编辑辅助 (`Alt+Shift+T` / `Alt+Shift+N`)**：一键翻译并替换（自动保留缩进和注释前缀），以及中英变量名生成（支持 `camelCase` / `PascalCase` / `snake_case` / `SCREAMING_SNAKE_CASE` / `kebab-case`）。
- **Markdown 翻译预览**：离线主题化预览，支持双语对照与仅译文分段切换、增量块更新与双向滚动同步。
- **侧边栏快译与历史**：简洁的“快译 + 内联历史”工作台，支持 9 种目标语言与自动检测、语言互换、可取消翻译请求、写回编辑器、复制结果、搜索和清空历史。
- **动态引擎链与熔断保护**：内置 `Google2` (`google2`)、`Google` (`google`)、`Bing` (`bing`) 以及 `OpenAI-Compatible`（含 DeepSeek 预设）。全部配置保存在 VS Code `settings.json`，API Key 安全存储在 VS Code `SecretStorage`（或环境变量），绝不写入明文。

## 常用命令

- `RsTrans: 打开控制中心` (`rstrans.openControlCenter`)
- `RsTrans: 切换目标语言`
- `RsTrans: 切换悬停翻译` (`Alt+Shift+H`)
- `RsTrans: 开关注释下行对照` (`Alt+Shift+Z`)
- `RsTrans: 翻译并替换` (`Alt+Shift+T`)
- `RsTrans: 翻译为变量名` (`Alt+Shift+N`)
- `RsTrans: 打开 Markdown 翻译预览`
- `RsTrans: 管理翻译 Provider`
- `RsTrans: 测试翻译 Provider 连通性`
- `RsTrans: 设置 API Key (SecretStorage)`
- `RsTrans: 清除 API Key (SecretStorage)`
- `RsTrans: 重置熔断器`
- `RsTrans: 清除翻译缓存`
- `RsTrans: 清空翻译历史`
- `RsTrans: 重启守护进程`
- `RsTrans: 打开设置`

## 配置说明

所有配置项位于 VS Code `settings.json` 的 `rstrans.*` 命名空间下，无独立 `config.json` 文件。默认仅启用单个 `Google2` (`google2`) 引擎；`type` 支持 `google2`、`google`、`bing`、`openaiCompatible`：

```json
{
  "rstrans.providers": [
    {
      "id": "google2",
      "type": "google2",
      "enabled": true
    }
  ]
}
```
