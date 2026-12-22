<h1 align="center">
  <a href="docs/image/logo.svg"><img src="docs/image/logo.svg" width="112" height="112" alt=""></a><br>
  windai
</h1>

<p align="center">
  一个轻量级 Agent Harness
</p>

<p align="center">
  <a href="README.md">[English]</a>
</p>

Windai 把可用的模型都封装成工具，让大语言模型（LLM）根据任务自行选择和调用。模型也能通过内置工具查阅 Windai 的使用文档、修改配置和编写扩展。想定制 Windai，直接告诉它你的需求即可。

## 快速开始

在仓库根目录运行

```sh
cargo run -p tui
```

编译并运行

```sh
cargo build -p tui --release
./target/release/windai
```

首次启动后，输入 `/login` 添加语言模型。

## Mod

Mod 是 Windai 的扩展包，支持热更新。每个话题（Topic）都可以单独启用或停用 Mod。

| 目录 | 内容 |
| --- | --- |
| `prompts` | 提示词 |
| `skills` | 技能 |
| `mcp` | 本地 MCP 服务或 `mcpServers` 配置 |
| `models` | 各提供商的模型列表 |

## 特性

* [x] 多个话题并行运行，互不干扰
* [x] 支持后台任务，同步任务

## 示例

### 审批

可以让 Windai 把审批规则写进 Mod 的系统提示词里。

> 帮我创建一个 Mod，在当前话题里启用。每次改文件或运行命令前，都先让我确认。

只有 Agent 主动申请审批时，Windai 才会暂停工具或模型调用并等待审批。

### Android · Termux

在 Android 手机上用 Termux 运行 Windai，编写 LSPosed 去广告模块。

<p align="left">
  <a href="docs/image/Screenshot1.jpg"><img src="docs/image/Screenshot1.jpg" width="30%" alt="Android 上的 Termux 显示 Windai 运行环境和可用模型"></a>
  <a href="docs/image/Screenshot2.jpg"><img src="docs/image/Screenshot2.jpg" width="30%" alt="在 Termux 中编写 LSPosed 去广告模块，右侧显示实例树"></a>
</p>

### TUI

同时启用语言模型和 OCR 模型。

<p align="left">
  <a href="docs/image/Snipaste1.png"><img src="docs/image/Snipaste1.png" width="40%" alt="桌面 TUI 中的模型列表"></a>
</p>

## 许可证

Windai 采用 [Apache 许可证 2.0 版](LICENSE)。
