<h1 align="center">
  <a href="docs/image/logo.svg"><img src="docs/image/logo.svg" width="112" height="112" alt="Windai logo"></a><br>
  windai
</h1>

<p align="center">
  A lightweight personal agent harness
</p>

<p align="center">
  <a href="README.zh-CN.md">[中文]</a> &nbsp;·&nbsp;
  <a href="#quick-start">Quick start</a> &nbsp;·&nbsp;
  <a href="#mods">Mods</a> &nbsp;·&nbsp;
  <a href="#approvals">Approvals</a> &nbsp;·&nbsp;
  <a href="#examples">Examples</a>
</p>

Windai makes every available model a tool, so a large language model (LLM) can decide which models to call for each task.

## Quick start

With Rust and Cargo installed, choose either option from the repository root.

**Build and run in one step**

```sh
cargo run -p tui
```

**Build and run the release binary**

```sh
cargo build -p tui --release
./target/release/windai
```

Enter `/login` to add a model. Choose a provider from the presets and select an adapter. Check the API URL, then enter the model ID and API key. Press Enter to review the settings and select **Confirm** to save. Windai stores the key locally in plain text.

Run `/login` again for each additional model. Windai groups these models in one extension package called `quickstart`, with a separate configuration file for each model. Model names must be unique within `quickstart`. For an ID such as `vendor/model`, Windai uses `model` as the name. Use `/models` or F8 to choose which models are active in the current topic.

You can send a path such as `/tmp/example.txt` directly in a message. To send a literal command, type an extra slash. For example, `//help` sends `/help`.

If you want to know how to do something or run into a problem, **ask Windai directly**. It can walk you through the next steps.

## Mods

A **Mod** is a Windai extension. It can configure models, guide the agent with system prompts, package reusable workflows as skills, and connect external tools through the Model Context Protocol (MCP). Use `/mods` to enable or disable Mods for the current topic.

The top-level `provider` field in a model configuration file identifies the origin of its models. `/login` uses the ID of the selected preset, such as `huawei_maas` for Huawei MaaS. The **Models** panel groups models by this ID across Mods and displays **Unspecified** if the field is absent.

When writing a Mod, you can use a custom ID such as `"provider": "My_Host-2"`. IDs may contain ASCII letters, digits, underscores and hyphens. The first character cannot be a digit. Run `/reload` after editing the file. Request rules can read the ID through `$ctx.provider`.

## Approvals

Tell Windai when you want the agent to ask for approval. It can write the system prompt for you.

> Before you change a file or run a command, ask for my approval every time. Save this rule as a Mod and enable it for this topic.

Windai pauses only the tool or model calls the agent flags for approval. You can **allow once** or **deny** each call.

## Examples

**Android · Termux** &nbsp; Windai compiled and running on the phone (left), writing an LSPosed module to block ads (right).

<p align="center">
  <a href="docs/image/Screenshot1.jpg"><img src="docs/image/Screenshot1.jpg" width="42%" alt="Windai in Termux on Android showing the runtime and available models"></a>
  <a href="docs/image/Screenshot2.jpg"><img src="docs/image/Screenshot2.jpg" width="42%" alt="LSPosed ad blocker development in Termux with the instance tree open"></a>
</p>

**Desktop** &nbsp; A language model and an OCR model enabled together.

<p align="center">
  <a href="docs/image/Snipaste1.png"><img src="docs/image/Snipaste1.png" width="85%" alt="Desktop TUI with a language model and an OCR model selected"></a>
</p>

## License

Windai is licensed under the [Apache License, Version 2.0](LICENSE).
