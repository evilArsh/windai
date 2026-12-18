<h1 align="center">
  <a href="docs/image/logo.svg"><img src="docs/image/logo.svg" width="112" height="112" alt="Windai 标志"></a><br>
  windai
</h1>

<p align="center">
  轻量级 Agent Harness
</p>

<p align="center">
  <a href="README.md">[English]</a> &nbsp;·&nbsp;
  <a href="#快速开始">快速开始</a> &nbsp;·&nbsp;
  <a href="#mod">Mod</a> &nbsp;·&nbsp;
  <a href="#审批">审批</a> &nbsp;·&nbsp;
  <a href="#示例">示例</a>
</p>

Windai 将所有可用模型封装为工具，让大语言模型（LLM）根据任务需要自主选择并调用。

## 快速开始

安装 Rust 和 Cargo 后，在仓库根目录任选一种方式启动 Windai。

**快速运行**

```sh
cargo run -p tui
```

**编译并运行发布版**

```sh
cargo build -p tui --release
./target/release/windai
```

输入 `/login` 添加模型。想做什么或遇到什么问题，都可以**直接问 Windai**，它会告诉你下一步怎么做。

## Mod

**Mod** 是 Windai 的扩展包。你可以用它配置模型、通过系统提示词指导 Agent、将常用流程封装为技能，或通过模型上下文协议（MCP）接入外部工具。在 `/mods` 中可以为当前话题启用或停用 Mod。

## 审批

告诉 Windai 哪些操作需要你审批，它会帮你写好相应的系统提示词。

> 每次改动文件或运行命令前，请先让我确认。帮我把这条规则做成一个 Mod，并在当前话题里启用。

Windai 只会暂停 Agent 主动申请审批的工具或模型调用。你可以对每次请求选择**允许一次**或**拒绝**。

## 示例

**Android · Termux**　左图为在手机上编译运行的 Windai，右图为编写 LSPosed 去广告模块的过程。侧栏可见后台模型和 OCR 调用。

<p align="center">
  <a href="docs/image/Screenshot1.jpg"><img src="docs/image/Screenshot1.jpg" width="42%" alt="Android 上的 Termux 显示 Windai 运行环境和可用模型"></a>
  <a href="docs/image/Screenshot2.jpg"><img src="docs/image/Screenshot2.jpg" width="42%" alt="在 Termux 中编写 LSPosed 去广告模块，右侧显示实例树"></a>
</p>

**桌面终端**　同时启用语言模型和 OCR 模型。

<p align="center">
  <a href="docs/image/Snipaste1.png"><img src="docs/image/Snipaste1.png" width="85%" alt="桌面 TUI 中的模型列表"></a>
</p>

## 许可证

Windai 采用 [Apache 许可证 2.0 版](LICENSE)。
