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

输入 `/login` 添加模型。从预设列表中选择提供商，再选择适配器，核对 API 地址，填写模型 ID 和 API 密钥。按 Enter 预览配置，选择 **Confirm** 确认保存。密钥以明文保存在本地。

每次添加模型都可以使用 `/login`。Windai 将这些模型统一放在名为 `quickstart` 的扩展包中，每个模型使用独立的配置文件。扩展包内的模型名称必须唯一。对于 `vendor/model` 形式的模型 ID，Windai 使用 `model` 作为名称。输入 `/models` 或按 F8，可选择当前话题启用的模型。

以 `/tmp/example.txt` 等路径开头的消息可以直接发送。若要将命令本身作为文本发送，请在开头多输入一个斜杠。例如，输入 `//help` 会发送 `/help`。

想做什么或遇到什么问题，都可以**直接问 Windai**，它会告诉你下一步怎么做。

## Mod

**Mod** 是 Windai 的扩展包。你可以用它配置模型、通过系统提示词指导 Agent、将常用流程封装为技能，或通过模型上下文协议（MCP）接入外部工具。在 `/mods` 中可以为当前话题启用或停用 Mod。

模型配置文件的顶层 `provider` 字段用于标识该文件中模型的来源。`/login` 自动写入所选预设的标识，例如 Huawei MaaS 的标识为 `huawei_maas`。**Models** 面板按该标识对不同 Mod 中的模型进行分组。缺少该字段时，面板显示 **Unspecified**。

手写 Mod 时可以自定义标识，例如 `"provider": "My_Host-2"`。标识仅允许使用英文字母、数字、下划线和连字符，首位不能是数字。修改配置后执行 `/reload` 即可刷新分组。请求规则可以通过 `$ctx.provider` 读取该标识。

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
