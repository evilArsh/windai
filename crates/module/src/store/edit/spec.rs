use crate::ModuleStore;
use crate::manifest::{MOD_MANIFEST, MOD_PROMPT_EXTS};
use ai::PROVIDERS;
use serde_json::{Value, json};

impl ModuleStore {
    pub fn mod_spec(&self) -> Value {
        json!({
            "root": self.dirs.mods_root(),
            "format": "A mod is an unpacked directory. Each files entry contains the full UTF-8 text for one slash-separated relative path. Reject links, hidden paths, parent segments and absolute paths.",
            "editing": "Install new mods without revision. Read before updating. Supply that revision and just the files to replace. Omitted files stay on disk. Preview runs the package scanner without publishing. Preserve redaction markers. Enter new credentials only in the local editor.",
            "manifest":{
                "path":MOD_MANIFEST,
                "name":"Required unique lowercase identifier, 2 to 40 characters matching ^[a-z][a-z0-9_-]{1,39}$.",
                "version":"Required positive 32-bit unsigned integer.",
                "default_enabled":"Boolean, defaults to false. Enables the mod when creating a new topic.",
                "description":"Optional string, at most 500 characters.",
                "skills":"Relative skill directory. Defaults to ./skills.",
                "prompts":"Relative directory for system prompts. Defaults to ./prompts.",
                "models":"Relative directory for provider JSON files. Defaults to ./models.",
                "mcp":"Relative directory for local server resources. Defaults to ./mcp.",
                "mcp_servers":"Optional object keyed by server identifier, with definitions described under server."
            },
            "server":{
                "name":"A letter or underscore, followed by letters, digits, hyphens or underscores. Maximum 40 characters.",
                "description":"Optional string.",
                "command":"Local program with whitespace-separated arguments. A ./ path is relative to mcp/<server name> and must resolve to a file inside this mod. Mutually exclusive with url.",
                "args":"Optional additional string arguments for command only. Parent path segments are forbidden.",
                "url":"Absolute remote MCP URL. Use exactly one of command and url.",
                "examples":{"local":{"command":"node","args":["./index.js"]},"remote":{"url":"https://example.invalid/mcp"}}
            },
            "prompts":{"extensions":MOD_PROMPT_EXTS,"format":"UTF-8, XML-compatible text files directly inside the prompts directory, in file name order."},
            "skills":{
                "format":"SKILL.md under the skills directory. Start with a YAML front matter block wrapped in --- lines, then the Markdown instructions. Discovery stops at the first SKILL.md in each subtree.",
                "name":"Unique nonempty string, truncated at 64 characters.",
                "description":"Nonempty string, truncated at 1024 characters."
            },
            "provider":{
                "path":"models/<file>.json",
                "provider":"Optional origin ID shared by every model in this file. Custom IDs are allowed and must match ^[A-Za-z_-][A-Za-z0-9_-]*$. The preset_ids list is for reference. Rules read the ID as $ctx.provider.",
                "preset_ids":PROVIDERS.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
                "adapter":["openai_completion","openai_responses","deepseek_ocr"],
                "base_url":"Required nonempty provider base URL.",
                "endpoint":"Optional request path. If missing or empty, the adapter chooses its default.",
                "api_key":"Required string. Install with an empty string until configured locally. On updates a blank or redacted key preserves the saved key. To change a credentialed base_url or endpoint, supply a different key in the same edit.",
                "models":"Optional array of model definitions. Defaults to an empty list."
            },
            "model":{
                "name":"Required unique name in the mod, 1 to 32 ASCII letters, digits, dots, hyphens or underscores.",
                "description":"Optional tool description. Defaults to provider ID followed by / and the model name, or just the model name when the provider is unspecified.",
                "context_window":"Optional LLM metadata, positive integer or capacity string such as 1m or 128Kb. Not part of config.",
                "config":"Optional JSON object merged into the outgoing request. LLMs stream by default. Set stream to false to disable streaming.",
                "rule":"Optional operation or ordered array of operations applied to the JSON request body. Use rule_spec to inspect syntax."
            }
        })
    }
}
