<!-- windai:downloads -->
## Download Windai ![Total downloads](https://img.shields.io/github/downloads/{{repository}}/total?style=flat-square&label=Total%20downloads&labelColor=26334D&color=07834D)

[![Windows x64 (ZIP)](https://img.shields.io/badge/Windows-x64-0078D4?style=for-the-badge&labelColor=26334D&logo=data:image/svg%2Bxml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0id2hpdGUiPjxwYXRoIGQ9Ik0xIDFoMTB2MTBIMXpNMTMgMWgxMHYxMEgxM3pNMSAxM2gxMHYxMEgxek0xMyAxM2gxMHYxMEgxM3oiLz48L3N2Zz4%3D)]({{windows-x86_64}})
[![macOS Apple silicon](https://img.shields.io/badge/macOS-Apple%20silicon-535F73?style=for-the-badge&logo=apple&logoColor=white&labelColor=26334D)]({{macos-arm64}})
[![macOS Intel](https://img.shields.io/badge/macOS-Intel-535F73?style=for-the-badge&logo=apple&logoColor=white&labelColor=26334D)]({{macos-x86_64}})
<br>
[![Linux x86_64](https://img.shields.io/badge/Linux-x86__64-C47500?style=for-the-badge&logo=linux&logoColor=white&labelColor=26334D)]({{linux-x86_64}})
[![Linux ARM64](https://img.shields.io/badge/Linux-ARM64-C47500?style=for-the-badge&logo=linux&logoColor=white&labelColor=26334D)]({{linux-arm64}})
[![Android Termux ARM64](https://img.shields.io/badge/Android-Termux%20ARM64-07834D?style=for-the-badge&logo=android&logoColor=white&labelColor=26334D)]({{android-arm64}})

[SHA-256 checksums]({{SHA256SUMS}})

## Update with an instruction

**Running Windai v0.4.3-alpha?** Paste the following instruction into your current Windai chat to update to **v0.5.0-alpha**. Finish other tasks and close other Windai instances first. Leave this chat open until the update finishes.

```text
Check my installed Windai version and https://github.com/evilArsh/windai/releases/latest.
Only upgrade from 0.4.3 to v0.5.0-alpha. If latest points elsewhere, check
https://github.com/evilArsh/windai/releases/tag/v0.5.0-alpha.
If the upgrade does not apply, report the installed version and stop.

Follow the migration instructions in the v0.5.0-alpha release notes.
Download the package for my platform and verify its SHA-256 checksum first.
Back up Windai and its data, then migrate and validate all Mods in a copy.
Preserve my topics, chat history, settings, and credentials. Keep secrets private.
Do not trigger a reload or use the old version's Mod management tools.

Stop and report any conflict. After validation, switch to the migrated Mods
and new executable. Roll back both if the switch fails.
Record the outcome and backup location. Once your final reply has been saved,
exit this Windai instance gracefully. Leave the next launch to me.
```

## Agent migration guide for v0.4.3-alpha to v0.5.0-alpha

The two versions use incompatible `mod.json` files. On a rescan, 0.4.3 may keep using a cached Mod after rejecting its new manifest. On restart, 0.4.3 cannot load the converted Mod. Topics and session logs keep their existing formats.

### Identify the installation and avoid reloads

- Confirm the running process, executable path, launch directory, and data root. Use a nonempty `WIND_ROOT_DIR`, resolving relative paths from the launch directory. Otherwise use `~/.windai`. The two binaries report `windai 0.4.3` and `windai 0.5.0` with `--version`, omitting the tag suffix.
- Stop if the installation, source, or version is uncertain, or if another instance, background task, or concurrent writer is active.
- Use ordinary filesystem operations, such as a local conversion script run through `fs/exec`. Avoid `/reload`, `R` in Mod diagnostics, `/login`, Mod edits and toggles, `mods/rescan`, `mods/install`, `mods/update`, and `mods/write_rule`.
- Read original files locally. The output of `mods/read_mod` masks secrets and cannot reconstruct the files. Keep credentials out of tool output, logs, and replies.

### Download and back up

1. Download the archive for the local OS and CPU and the `SHA256SUMS` file from the same release. For Termux on ARM64, use the Android archive. Match the exact filename and verify SHA-256 before extracting into a separate directory. Run the extracted `windai` or `windai.exe` only with `--version` to verify the target version.
2. Back up the executable and the entire data root outside that root. Preserve permissions. Copy all of `mods/` to a staging directory on the same filesystem, outside both `mods/` and `sessions/`. Restrict backups and staging to the current user.
3. Record original paths, versions, and checksums. If an earlier update stopped midway, reconcile the installed files with the backup before proceeding. Never overwrite a backup or convert a Mod twice.

### Migrate the staged copy

Inspect every `mods/*/mod.json`, including `quickstart` and disabled Mods. Record the original resource paths before editing. Preserve unrelated files. If there are no Mods, skip the directory switch.

Stop and report the affected paths if you find duplicate keys or Mod names, unknown manifest fields, mixed formats, symlinks, paths outside the Mod, overlapping resource roots, or conflicting destinations.

| 0.4.3 manifest field | Migration to 0.5.0 |
| --- | --- |
| `name`, `description` | Preserve the name, installation directory, and optional description. Topics refer to the manifest name, which may differ from the directory name. |
| `version` | Convert the Mod's positive integer version to a decimal string, for example `7` to `"7"`. |
| `default_enabled` | Preserve the boolean. Write `false` if omitted. This setting affects new topics only. |
| `models`, `prompts`, `skills`, `mcp` | Resolve each old path relative to the Mod root. Each defaults to a directory named after the field. Move its contents to that fixed directory under the Mod root. Skip the move if already there or if both paths are absent. Remove all four fields from the manifest. |
| `mcp_servers` | Write the nonempty object directly to `mcp/servers.json`, creating `mcp/` as needed. Use server names as top-level keys without a `mcpServers` wrapper. Skip file creation for an empty or absent object. Remove `mcp_servers` from the manifest. |

For example, start with this 0.4.3 `mod.json`.

```json
{"name":"demo","version":7,"models":"./providers","mcp_servers":{"docs":{"url":"https://example.org/mcp"}}}
```

Move `providers/` to `models/` and write this 0.5.0 `mod.json`.

```json
{"name":"demo","version":"7","default_enabled":false}
```

Write the server definitions to `mcp/servers.json` in the same Mod.

```json
{"docs":{"url":"https://example.org/mcp"}}
```

### Validate before switching

- **Manifests.** Read the staged files again. Each manifest must contain `name`, `version`, and `default_enabled`. Only `description` is optional. Compare names, default settings, resource identifiers, and checksums of unchanged files with the originals.
- **Models.** Preserve provider JSON files, model names, `api_key`, `config`, and `rule`. Version 0.5.0 scans JSON files recursively under `models/`. Version 0.4.3 scanned only the top level. Stop if nested files would introduce models, duplicate names, or parsing errors, or if a provider has a blank `base_url`.
- **Prompts and skills.** Check top-level `.md`, `.txt`, and `.html` files in `prompts/` and all `SKILL.md` files and supporting assets under `skills/`.
- **MCP servers.** Check names and definitions without starting services. Each name must be a single portable directory name. Remote URLs must use HTTP or HTTPS. Resolve local `./` command and argument paths from `mcp/<server-name>/` if present, otherwise from the Mod root. Verify files, permissions, and working directories. Stop if an existing `servers.json` would conflict or activate previously unused services.
- **Sessions.** Leave `sessions/<topic>/meta.json` at version 2 with its existing `enabled_mods`, `disabled_models`, working directory, and configuration. Do not rewrite `sessions/` or restore older JSONL files over new messages.

### Switch versions and handle failures

Recheck that the original executable and Mods have not changed. Prevent concurrent launches during the switch.

**If the OS locks the running executable**, as on Windows, arrange an independent local updater before replacing anything. Tell the user where it will write the result. Have it wait for Windai to exit gracefully and the files to unlock before performing both replacements. If this is unavailable, keep the staged files and stop before switching.

1. Rename the original `mods/` directory to retain it, then rename the validated copy to `mods/`. Replace the executable by renaming the verified file from the installation directory into place. Preserve execute permissions and never truncate the running binary. Record each step because the two replacements cannot form one atomic operation.
2. Verify the installed executable's checksum and `--version`, then read back the manifests. If any replacement or check fails, restore the original executable and Mods in reverse order and verify both. Keep backups, failed files, and redacted logs. If recovery is uncertain, report it and leave Windai stopped.
3. Record the version, number of migrated Mods, backup location, and outcome. Report only completed steps. If the updater is still waiting for the executable to unlock, say that the switch is pending.

### Exit after saving the final reply

Exiting during a tool call marks the turn as `aborted`. In the main conversation's last tool call, start an independent local helper with standard input, output, and error detached. Let the tool return, then send the final reply.

- Use a unique marker in the call to locate the session and tool request. Match its `call_id` to the tool's `spawn` record. The record's `parent` and `by_turn` identify the main conversation's `node` and `turn_id`. Cancel automatic exit if the match is ambiguous.
- Have the helper read newly appended JSONL records without modifying them. Wait for a complete record matching that node and turn with `kind=message`, `data.role=assistant`, and `stop_reason` absent or equal to `end`. A fixed delay, the newest file, or a child task's reply cannot establish completion.
- On Unix, recheck the original process identity and confirm no new task has started. Send one `SIGTERM` to that Windai instance and verify it exits. On timeout, uncertain identity, new activity, or lack of automatic exit support, cancel automatic exit and ask the user to use `/quit` or `Ctrl+D` when idle. Never force termination or restart Windai automatically.

### On the next manual launch

Open Windai from the original working directory. Check diagnostics in `/mods`, model availability in `/models`, and chat history in `/resume`. To roll back, exit all instances and restore the old executable and Mods together. Preserve the latest session logs.

<!-- windai:/downloads -->
