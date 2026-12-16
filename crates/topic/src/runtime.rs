use super::storage::TopicFile;
use mcp::{McpEvent, RegistryHandle};
use serde::Serialize;
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tools::{tool, tool_router};
use utils::dirs::AppDirs;

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RuntimeInfo {
    pub operating_system: String,
    pub os_version: String,
    pub architecture: &'static str,
    pub windai_version: &'static str,
    pub current_work_directory: String,
    pub data_root: PathBuf,
    pub mods_root: PathBuf,
    pub sessions_root: PathBuf,
    pub topic_id: String,
    pub topic_directory: PathBuf,
    pub topic_metadata: PathBuf,
    pub directory_guide: &'static str,
    pub tools: &'static str,
}

fn os_version() -> String {
    if OS == "linux"
        && let Ok(info) = fs::read_to_string("/etc/os-release")
        && let Some(line) = info.lines().find_map(|s| s.strip_prefix("PRETTY_NAME="))
    {
        return line.trim_matches('"').to_owned();
    }
    let (program, args): (&str, &[&str]) = match OS {
        "macos" => ("/usr/bin/sw_vers", &["-productVersion"]),
        "windows" => ("cmd.exe", &["/D", "/C", "ver"]),
        _ => ("/usr/bin/uname", &["-sr"]),
    };
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into())
}

impl RuntimeInfo {
    pub(crate) fn new(dirs: &AppDirs, file: &TopicFile) -> Self {
        Self {
            operating_system: OS.into(),
            os_version: os_version(),
            architecture: ARCH,
            windai_version: env!("CARGO_PKG_VERSION"),
            current_work_directory: file.work_directory.to_string_lossy().into_owned(),
            data_root: dirs.root().to_owned(),
            mods_root: dirs.mods_root(),
            sessions_root: dirs.sessions_root(),
            topic_id: file.id.clone(),
            topic_directory: dirs.topic_dir(&file.id),
            topic_metadata: dirs.topic_meta(&file.id),
            directory_guide: "DataRoot stores Windai data. ModsRoot contains shared Mod directories. SessionsRoot contains one directory per topic. TopicDirectory holds session logs and TopicMetadata records enabled Mods and model choices.",
            tools: "Use the declared runtime, topic and session tools for this topic. Consult mod_spec and rule_spec before editing a Mod. Validate and preview first. A Mod file update affects every topic using it. Disabling a Mod affects this topic only.",
        }
    }
}

#[derive(Clone)]
pub struct Runtime {
    pub(crate) info: Arc<RuntimeInfo>,
    pub(crate) registry: RegistryHandle,
}

#[tool_router(host, source = "runtime")]
impl Runtime {
    #[tool(
        description = "Inspect Windai version, OS, architecture, current topic and data paths with their purposes."
    )]
    pub fn environment(&self) -> &RuntimeInfo {
        &self.info
    }

    #[tool(
        description = "List MCP services visible to this topic, connection status, failure stage and available tools."
    )]
    pub fn services(&self) -> Vec<McpEvent> {
        self.registry.services()
    }
}
