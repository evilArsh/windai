use module::{ModFiles, ModuleStore};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;
use utils::dirs::AppDirs;

fn workspace() -> (TempDir, ModuleStore) {
    let temp = TempDir::new().unwrap();
    let store = ModuleStore::open(AppDirs::under(temp.path())).unwrap();
    (temp, store)
}

#[test]
fn rescan_reports_only_safe_diagnostics_and_remembers_the_last_valid_package() {
    let (_tmp, store) = workspace();
    store.install(documents()).unwrap();
    let broken = store.dirs().mod_root("bad");
    fs::create_dir_all(&broken).unwrap();
    fs::write(
        broken.join("mod.json"),
        r#"{"name":"bad","version":"private-malformed-value"}"#,
    )
    .unwrap();
    let path = store.dirs().mod_root("demo").join("models/example.json");
    let original = fs::read(&path).unwrap();
    let mut provider: Value = serde_json::from_slice(&original).unwrap();
    provider["models"][0]["rule"] = json!({"kind":"private-invalid-operation"});
    fs::write(&path, provider.to_string()).unwrap();
    store.rescan().unwrap();
    let issues = store.diagnostics();
    assert_eq!(issues.len(), 2);
    assert!(!json!(issues).to_string().contains("private-"));
    assert_eq!(issues[0].path, "bad/mod.json");
    assert!(!issues[0].retained_previous);
    assert_eq!(issues[1].path, "demo/models/example.json");
    assert_eq!(issues[1].reason, "invalid model rule");
    assert!(issues[1].retained_previous);
    assert!(
        store.snapshot().get("demo").unwrap().models[0]
            .rule_str
            .is_none()
    );
    fs::write(&path, original).unwrap();
    fs::write(broken.join("mod.json"), r#"{"name":"bad","version":1}"#).unwrap();
    store.rescan().unwrap();
    assert!(store.diagnostics().is_empty());
    assert_eq!(store.list().len(), 2);
}

#[test]
fn a_secret_cannot_be_recovered_through_preview_or_a_retargeted_placeholder() {
    let (_tmp, store) = workspace();
    let mut files = documents();
    let key = "models/example.json";
    let mut provider: Value = serde_json::from_str(&files.files[key]).unwrap();
    provider["models"][0]["rule"] = json!({"kind":"set","path":"api_key","value":"private-rule"});
    files.files.insert(key.into(), provider.to_string());
    files.files.insert(
        "mod.json".into(),
        json!({
            "name":"demo","version":1,
            "mcp_servers":{
                "local":{"command":"node ./index.js","args":["private-argument"]},
                "remote":{"url":"https://example.invalid/mcp?token=private-remote"}
            }
        })
        .to_string(),
    );
    files
        .files
        .insert("mcp/local/index.js".into(), "export {};".into());
    store.install(files).unwrap();
    let mut change = store.read_mod("demo").unwrap();
    assert!(!json!(change).to_string().contains("private-"));
    assert!(store.preview_mod(&change).unwrap().files.is_empty());
    let mut rule = store.read_rule("demo", "chat").unwrap();
    assert!(!json!(rule).to_string().contains("private-"));
    let original = rule.clone();
    rule.rule.as_mut().unwrap()["path"] = json!("public");
    assert!(store.write_rule(rule.clone()).is_err());
    rule.rule = Some(json!({"kind":"compute","path":"destination","expr":"$ctx.base_url"}));
    let preview = store
        .preview_rule(&rule, json!({"authorization":"private-body"}))
        .unwrap();
    assert!(!json!(preview).to_string().contains("private-"));
    let mut destination: Value = serde_json::from_str(&change.files[key]).unwrap();
    destination["base_url"] = json!("https://other.invalid");
    change.files.insert(key.into(), destination.to_string());
    assert!(store.update(change).is_err());
    assert_eq!(store.read_rule("demo", "chat").unwrap(), original);
}

fn draft() -> ModFiles {
    ModFiles {
        name: "demo".into(),
        revision: None,
        files: [
            ("mod.json".into(), json!({"name":"demo","version":1}).to_string()),
            ("models/example.json".into(), json!({
                "provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
                "models":[{"name":"chat"}]
            }).to_string()),
            ("prompts/guide.md".into(),"Answer concisely.".into()),
            ("skills/example/SKILL.md".into(),"---\nname: demo-example\ndescription: Example skill\n---\nSummarize the selected text.".into()),
        ].into(),
    }
}

fn documents() -> ModFiles {
    let mut files = draft();
    files.files.insert("models/example.json".into(),json!({
        "provider":"test_host","adapter":"openai_completion","api_key":"private-provider-key",
        "base_url":"https://example.invalid/v1?access_token=private-url",
        "models":[
            {"name":"chat","config":{"temperature":0.3,"headers":{"X-API-Key":"private-header"}}},
            {"name":"other","context_window":"1m","rule":{"kind":"remove","path":"top_p"}}
        ]
    }).to_string());
    files
}

#[test]
fn provider_destinations_require_fresh_credentials_and_key_rotation_never_echoes_them() {
    let (_tmp, store) = workspace();
    store.install(documents()).unwrap();
    let path = "models/example.json";
    let mut change = store.read_mod("demo").unwrap();
    let original: Value = serde_json::from_str(&change.files[path]).unwrap();
    for (field, destination) in [
        ("base_url", "https://other.invalid"),
        ("endpoint", "/other"),
    ] {
        for replacement in [
            original["api_key"].clone(),
            json!(""),
            json!("   "),
            Value::Null,
            json!("private-provider-key"),
        ] {
            let mut provider = original.clone();
            provider[field] = json!(destination);
            provider["api_key"] = replacement;
            change.files.insert(path.into(), provider.to_string());
            assert!(store.preview_mod(&change).is_err());
            let error = store.update(change.clone()).unwrap_err();
            assert!(!error.to_string().contains("private-"));
        }
    }
    let mut provider = original;
    for key in ["private-rotated", "private-new-provider"] {
        provider["api_key"] = json!(key);
        if key == "private-new-provider" {
            provider["base_url"] = json!("https://other.invalid");
            provider["endpoint"] = json!("/v2/completions");
        }
        change.files.insert(path.into(), provider.to_string());
        let preview = store.preview_mod(&change).unwrap();
        assert!(!json!(preview).to_string().contains("private-"));
        let result = store.update(change).unwrap();
        assert!(!json!(result).to_string().contains("private-"));
        let snapshot = store.snapshot();
        let model = &snapshot.get("demo").unwrap().models[0];
        assert_eq!(model.api_key, key);
        assert_eq!(model.endpoint.as_deref(), provider["endpoint"].as_str());
        change = store.read_mod("demo").unwrap();
        assert!(!json!(change).to_string().contains("private-"));
    }
}

#[test]
fn preview_does_not_publish_and_updates_keep_other_resources() {
    let (_tmp, store) = workspace();
    let dir = store.dirs().mod_root("demo");
    let new = draft();
    let spec = store.mod_spec();
    assert_eq!(spec["root"], json!(store.dirs().mods_root()));
    let preview = store.preview_mod(&new).unwrap();
    assert_eq!(preview.info.name, "demo");
    assert_eq!(preview.models, ["chat"]);
    assert!(preview.usable_llms.is_empty());
    assert!(!dir.exists());
    assert!(store.list().is_empty());
    let installed = store.install(new.clone()).unwrap();
    assert_eq!(installed, preview.info);
    assert!(store.install(new.clone()).is_err());
    assert!(store.update(new).is_err());
    let loaded = store.snapshot();
    let demo = loaded.get("demo").unwrap();
    assert_eq!(demo.skills[0].name, "demo-example");
    assert_eq!(demo.prompts[0].content, "Answer concisely.");
    assert_eq!(
        fs::canonicalize(dir.join("skills/example/SKILL.md"))
            .unwrap()
            .to_str(),
        Some(demo.skills[0].path.as_str())
    );

    fs::write(dir.join("preserve.bin"), [0, 0xff, 1]).unwrap();
    let mut change = store.read_mod("demo").unwrap();
    assert!(!change.files.contains_key("preserve.bin"));
    let stale = change.clone();
    change.files = [("prompts/guide.md".into(), "Be precise.".into())].into();
    let preview = store.preview_mod(&change).unwrap();
    assert_eq!(preview.files, ["prompts/guide.md"]);
    assert_eq!(
        fs::read_to_string(dir.join("prompts/guide.md")).unwrap(),
        "Answer concisely."
    );
    store.update(change).unwrap();
    assert!(
        store
            .update(stale)
            .unwrap_err()
            .to_string()
            .contains("revision")
    );
    assert_eq!(fs::read(dir.join("preserve.bin")).unwrap(), [0, 0xff, 1]);
    let edited = store.snapshot();
    let demo = edited.get("demo").unwrap();
    assert_eq!(demo.prompts[0].content, "Be precise.");
    assert_eq!(demo.skills[0].name, "demo-example");
    assert_eq!(demo.models[0].name, "chat");
    store.rescan().unwrap();
    assert_eq!(
        store.read_mod("demo").unwrap().files["prompts/guide.md"],
        "Be precise."
    );
}

#[test]
fn validation_and_collisions_leave_disk_and_catalog_untouched() {
    let (_tmp, store) = workspace();
    let dir = store.dirs().mod_root("demo");
    store.install(documents()).unwrap();
    let original = store.read_mod("demo").unwrap();
    let snapshot = store.snapshot();
    let bytes = fs::read(dir.join("models/example.json")).unwrap();
    for (name, text) in [
        ("mod.json", r#"{"name":"wrong","version":1}"#),
        (
            "mod.json",
            r#"{"name":"demo","version":1,"models":"../outside"}"#,
        ),
        ("skills/malformed/SKILL.md", "bad"),
        ("models/bad.json", "{"),
        (
            "models/new.json",
            r#"{"provider":"test_host","adapter":"openai_completion","base_url":"url","api_key":"","models":[{"name":"bad","rule":{"kind":"invalid"}}]}"#,
        ),
        ("../outside", "escape"),
        ("prompts/../../outside", "escape"),
        (r"prompts\..\outside", "escape"),
        ("C:/outside", "escape"),
        ("/outside", "escape"),
        ("prompts//file.md", "escape"),
        ("models/.env", "private"),
    ] {
        let mut change = original.clone();
        change.files.clear();
        change.files.insert("prompts/a.md".into(), "changed".into());
        change.files.insert(name.into(), text.into());
        assert!(store.preview_mod(&change).is_err(), "{name}");
        assert!(store.update(change).is_err(), "{name}");
        assert!(Arc::ptr_eq(&snapshot, &store.snapshot()));
        assert_eq!(store.read_mod("demo").unwrap(), original);
        assert_eq!(fs::read(dir.join("models/example.json")).unwrap(), bytes);
        assert!(!dir.join("prompts/a.md").exists());
    }
    for bad in ["..", ".", "/tmp", "C:/temp", "my/mod", "con"] {
        let mut new = draft();
        new.name = bad.into();
        assert!(store.install(new).is_err());
        assert!(store.read_mod(bad).is_err());
    }
    fs::write(dir.join("prompts/guide.md"), "manual change").unwrap();
    assert!(store.update(original).is_err());
    assert_eq!(
        fs::read_to_string(dir.join("prompts/guide.md")).unwrap(),
        "manual change"
    );
}

#[test]
fn read_and_round_trip_preserve_credentials_without_exposing_them() {
    let (_tmp, store) = workspace();
    let files = documents();
    assert!(!format!("{files:?}").contains("private-"));
    let preview = store.preview_mod(&files).unwrap();
    assert_eq!(preview.usable_llms, ["chat", "other"]);
    assert!(!json!(preview).to_string().contains("private-"));
    store.install(files).unwrap();
    let mut change = store.read_mod("demo").unwrap();
    assert!(!json!(change).to_string().contains("private-"));
    assert!(store.preview_mod(&change).unwrap().files.is_empty());
    let mut provider: Value = serde_json::from_str(&change.files["models/example.json"]).unwrap();
    provider["api_key"] = json!("");
    provider["models"][0]["context_window"] = json!("1m");
    change
        .files
        .insert("models/example.json".into(), provider.to_string());
    assert_eq!(
        store.preview_mod(&change).unwrap().files,
        ["models/example.json"]
    );
    store.update(change).unwrap();
    let snapshot = store.snapshot();
    let model = &snapshot.get("demo").unwrap().models[0];
    assert_eq!(model.api_key, "private-provider-key");
    assert!(model.base_url.contains("private-url"));
    assert_eq!(
        model.config.as_ref().unwrap()["headers"]["X-API-Key"],
        "private-header"
    );
    assert_eq!(model.context_window.as_deref(), Some("1m"));
}

#[test]
fn model_rules_compile_preview_and_persist_only_on_the_target_provider() {
    let (_tmp, store) = workspace();
    let mut files = documents();
    files.files.insert(
        "mod.json".into(),
        json!({"name":"demo","version":1,"models":"./custom/providers"}).to_string(),
    );
    let provider = files.files.remove("models/example.json").unwrap();
    files
        .files
        .insert("custom/providers/local.json".into(), provider);
    store.install(files).unwrap();
    let path = store
        .dirs()
        .mod_root("demo")
        .join("custom/providers/local.json");
    let before: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut change = store.read_rule("demo", "chat").unwrap();
    assert!(change.rule.is_none());
    assert!(store.read_rule("demo", "missing").is_err());
    change.rule = Some(
        json!({"kind":"when","cond":{"and":[{"eq":["$ctx.name","chat"]},{"eq":["$ctx.provider","test_host"]}]},"then":[
            {"kind":"set","path":"temperature","value":0.1},
            {"kind":"remove","path":"top_p"}
        ]}),
    );
    store.validate_rule(&change).unwrap();
    let preview = store
        .preview_rule(&change, json!({"top_p":0.8,"api_key":"private-request"}))
        .unwrap();
    assert_eq!(preview.before["top_p"], 0.8);
    assert_eq!(preview.after["temperature"], 0.1);
    assert!(preview.after.get("top_p").is_none());
    assert!(!json!(preview).to_string().contains("private-"));
    assert!(store.read_rule("demo", "chat").unwrap().rule.is_none());
    store.write_rule(change.clone()).unwrap();
    assert!(store.write_rule(change.clone()).is_err());
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(after["models"][1], before["models"][1]);
    assert_eq!(after["models"][0]["config"], before["models"][0]["config"]);
    assert_eq!(after["api_key"], before["api_key"]);
    assert_eq!(after["models"][0]["rule"], json!(change.rule));

    let mut edited = store.read_rule("demo", "chat").unwrap();
    edited.rule = Some(json!([{"kind":"when","cond":{"unknown":true},"then":[]}]));
    assert!(store.validate_rule(&edited).is_err());
    assert!(store.preview_rule(&edited, json!({})).is_err());
    assert!(store.write_rule(edited.clone()).is_err());
    assert_eq!(store.read_rule("demo", "chat").unwrap().rule, change.rule);
    edited.rule = Some(store.rule_spec()["example"]["rule"].clone());
    store.write_rule(edited).unwrap();
    let mut delete = store.read_rule("demo", "chat").unwrap();
    delete.rule = None;
    store.write_rule(delete).unwrap();
    let reopened = ModuleStore::open(store.dirs().clone()).unwrap();
    assert!(reopened.read_rule("demo", "chat").unwrap().rule.is_none());
    assert!(reopened.read_rule("demo", "other").unwrap().rule.is_some());
    let final_data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(final_data, before);
}
