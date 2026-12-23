<h1 align="center">
  <a href="docs/image/logo.svg"><img src="docs/image/logo.svg" width="112" height="112" alt="Windai logo"></a><br>
  windai
</h1>

<p align="center">
  A lightweight agent harness
</p>

<p align="center">
  <a href="./docs/README.zh-CN.md">[中文]</a>
</p>

Windai makes each available model a tool, so a large language model (LLM) can choose which models to call for each task. The LLM can also use built-in tools to read Windai’s documentation, change settings, and write extensions. To customize Windai, just tell it what you want.

## Quick start

Run Windai from the repository root.

```sh
cargo run -p tui
```

Or build and run the release version.

```sh
cargo build -p tui --release
./target/release/windai
```

The first time you start Windai, enter `/login` to add a language model.

## Mods

A Mod is a Windai extension that reloads automatically when you edit it. You can enable or disable Mods independently for each topic.

| Directory | Contents |
| --- | --- |
| `prompts` | Prompts |
| `skills` | Skills |
| `mcp` | Local Model Context Protocol (MCP) servers or `mcpServers` configuration |
| `models` | Model lists by provider |

## Features

* [x] Multiple topics run independently in parallel
* [x] Tasks can run synchronously or in the background

## Examples

### Approvals

Ask Windai to add approval rules to a Mod’s system prompt.

> Create a Mod and enable it for this topic. Always ask for my approval before editing a file or running a command.

Windai pauses a tool or model call only when the agent explicitly requests approval.

### Android · Termux

Using Windai in Termux on an Android phone to write an LSPosed module that blocks ads.

<p align="left">
  <a href="docs/image/Screenshot1.jpg"><img src="docs/image/Screenshot1.jpg" width="30%" alt="Windai in Termux on Android showing the runtime and available models"></a>
  <a href="docs/image/Screenshot2.jpg"><img src="docs/image/Screenshot2.jpg" width="30%" alt="LSPosed ad blocker development in Termux with the instance tree open"></a>
</p>

### TUI

A language model and an OCR model enabled together.

<p align="left">
  <a href="docs/image/Snipaste1.png"><img src="docs/image/Snipaste1.png" width="40%" alt="Desktop TUI with a language model and an OCR model selected"></a>
</p>

## License

Windai is licensed under the [Apache License, Version 2.0](LICENSE).
