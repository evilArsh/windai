use ai::AdapterType;
use module::{ActiveView, AppDirs, ModuleStore, ResourceRegistry, ResourceStatus};
use module_models::{ModelEditor, ModelKey, ModelRule, get, iter, provider};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn chat() -> ModelKey {
    ModelKey {
        source: "demo".to_owned(),
        model: "chat".into(),
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn setup(provider_json: &str) -> (TempDir, ModuleStore) {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("mods/demo");
    write(
        &root.join("mod.json"),
        r#"{"name":"demo","version":"1","default_enabled":true}"#,
    );
    write(&root.join("models/provider.json"), provider_json);
    let mut registry = ResourceRegistry::new();
    registry.register(provider()).unwrap();
    let store = ModuleStore::open(AppDirs::under(temp.path()), registry).unwrap();
    (temp, store)
}

fn active(store: &ModuleStore) -> ActiveView {
    let selected = store
        .snapshot()
        .modules()
        .map(|(name, _)| name.clone())
        .collect();
    store.snapshot().active(&selected)
}

#[test]
fn loads_models_and_keeps_mods_independently_addressable() {
    let (_temp, store) = setup(
        r#"{
          "provider":"demo_provider", "adapter":"openai_responses",
          "base_url":"https://example.invalid/v1", "api_key":"secret",
          "models":[{"name":"chat","description":"Chat model"}]
        }"#,
    );
    let view = active(&store);
    let models: Vec<_> = iter(&view).collect();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].name, "chat");
    assert_eq!(models[0].source, "demo");
    assert_eq!(models[0].adapter, AdapterType::OpenAIResponses);
    assert_eq!(models[0].api_key, "secret");
    let key = module::ResourceKey::new("demo", "models", "chat");
    assert_eq!(get(&view, &key).unwrap().name, "chat");
}

#[test]
fn provider_rejects_empty_model_names() {
    let (_temp, store) = setup(
        r#"{
          "provider":"demo", "adapter":"openai_completion", "base_url":"url", "api_key":"key",
          "models":[{"name":""}]
        }"#,
    );
    let snapshot = store.snapshot();
    assert_eq!(
        snapshot.status("demo", "models"),
        Some(ResourceStatus::Failed)
    );
    assert!(
        snapshot.diagnostics()[0]
            .reason
            .contains("invalid model name")
    );
}

#[test]
fn invalid_provider_and_duplicate_model_are_failed_slots() {
    let (_temp, store) = setup(
        r#"{
          "provider":"demo", "adapter":"openai_completion", "base_url":"url", "api_key":"key",
          "models":[{"name":"chat"},{"name":"chat"}]
        }"#,
    );
    let package = store.list().into_iter().next().unwrap();
    assert_eq!(
        store.snapshot().status(package.name(), "models"),
        Some(ResourceStatus::Failed)
    );
    assert!(
        store
            .snapshot()
            .diagnostics()
            .iter()
            .any(|item| item.reason.contains("duplicate"))
    );

    let (_temp, store) = setup("{ invalid json");
    let package = store.list().into_iter().next().unwrap();
    assert_eq!(
        store.snapshot().status(package.name(), "models"),
        Some(ResourceStatus::Failed)
    );
}

#[test]
fn reads_provider_text_unchanged() {
    let text = r#"{"provider":"demo","api_key":"secret","models":[{"name":"chat","config":{"token":"nested"}}]}"#;
    let (_tmp, store) = setup(text);
    let draft = store.read_mod("demo").unwrap();
    assert_eq!(draft.files["models/provider.json"], text);
}

#[test]
fn model_editor_validates_previews_writes_and_clears_rules() {
    let (_temp, store) = setup(
        r#"{
          "provider":"demo", "adapter":"openai_completion", "base_url":"url", "api_key":"secret",
          "models":[{"name":"chat"}]
        }"#,
    );
    let editor = ModelEditor::new(&store);
    let current = editor.read_rule(chat()).unwrap();
    assert!(current.rule.is_none());
    editor.validate_rule(&current).unwrap();
    let mut changed = current.clone();
    changed.rule = Some(
        serde_json::from_value(json!({"kind":"set","path":"temperature","value":0.2})).unwrap(),
    );
    let preview = editor
        .preview_rule(&changed, json!({"messages":[]}))
        .unwrap();
    assert_eq!(preview.before, json!({"messages":[]}));
    assert_eq!(preview.after["temperature"], 0.2);
    editor.validate_rule(&changed).unwrap();
    editor.write_rule(changed.clone()).unwrap();
    let saved = editor.read_rule(chat()).unwrap();
    assert!(saved.rule.is_some());
    let raw =
        fs::read_to_string(store.dirs().mods_root().join("demo/models/provider.json")).unwrap();
    assert!(raw.contains("secret"));
    let mut clear = saved;
    clear.rule = None;
    editor.write_rule(clear).unwrap();
    assert!(editor.read_rule(chat()).unwrap().rule.is_none());
}

#[test]
fn model_editor_rejects_stale_revision_and_invalid_rules() {
    let (_temp, store) = setup(
        r#"{"provider":"demo","adapter":"openai_completion","base_url":"url","api_key":"key","models":[{"name":"chat"}]}"#,
    );
    let editor = ModelEditor::new(&store);
    let mut current = editor.read_rule(chat()).unwrap();
    current.revision = "stale".into();
    current.rule = Some(serde_json::from_value(json!({"kind":"remove","path":"k"})).unwrap());
    assert!(editor.validate_rule(&current).is_err());
}

#[test]
fn model_rule_preview_preserves_model_context() {
    let (_temp, store) = setup(
        r#"{"provider":"demo","adapter":"openai_completion","base_url":"https://user:pass@example.invalid/v1?token=secret","api_key":"secret-key","models":[{"name":"chat"}]}"#,
    );
    let editor = ModelEditor::new(&store);
    let current = editor.read_rule(chat()).unwrap();
    let mut change = current;
    change.rule = Some(
        serde_json::from_value(json!({
            "kind": "compute",
            "path": "leak",
            "expr": "$ctx.base_url"
        }))
        .unwrap(),
    );
    let preview = editor.preview_rule(&change, json!({"leak": ""})).unwrap();
    assert_eq!(
        preview.after["leak"],
        "https://user:pass@example.invalid/v1?token=secret"
    );
}

#[test]
fn rule_target_round_trips_without_nested_or_unknown_fields() {
    let input = json!({"source":"demo","model":"chat","revision":"r","rule":null});
    let change: ModelRule = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(change.target, chat());
    assert_eq!(serde_json::to_value(change).unwrap(), input);
    for invalid in [
        json!({"source":"demo","model":"chat","revision":"r","rule":null,"extra":true}),
        json!({"target":{"source":"demo","model":"chat"},"revision":"r","rule":null}),
        json!({"source":"../bad","model":"chat","revision":"r","rule":null}),
    ] {
        assert!(serde_json::from_value::<ModelRule>(invalid).is_err());
    }
}

#[test]
fn missing_rule_is_not_a_request_to_delete() {
    let mut input = json!({"source":"demo","model":"chat","revision":"r"});
    assert!(serde_json::from_value::<ModelRule>(input.clone()).is_err());
    input["rule"] = serde_json::Value::Null;
    assert!(
        serde_json::from_value::<ModelRule>(input)
            .unwrap()
            .rule
            .is_none()
    );
}

#[test]
fn repairs_invalid_provider_without_parsing_previous_text() {
    let (_tmp, store) = setup("{");
    let mut draft = store.read_mod("demo").unwrap();
    assert_eq!(draft.files["models/provider.json"], "{");
    draft.files.insert("models/provider.json".into(),r#"{"provider":"demo","adapter":"openai_completion","base_url":"url","api_key":"","models":[]}"#.into());
    store.update(draft).unwrap();
    assert!(store.diagnostics().is_empty());
}

#[test]
fn preview_uses_candidate_context_and_writes_only_the_target() {
    let (_tmp, store) = setup(
        r#"{"provider":"test","base_url":"url","adapter":"openai_completion","api_key":"key","models":[{"name":"chat","context_window":8192},{"name":"vision","context_window":"1m","config":{"vendor":true}}]}"#,
    );
    let editor = ModelEditor::new(&store);
    let mut edit = editor.read_rule(chat()).unwrap();
    edit.rule = Some(
        serde_json::from_value(json!({"kind":"compute","path":"x","expr":"$ctx.rule_str"}))
            .unwrap(),
    );
    let result = editor.preview_rule(&edit, json!({})).unwrap();
    assert_eq!(
        result.after["x"],
        serde_json::to_string(edit.rule.as_ref().unwrap().operations()).unwrap()
    );
    let package = editor.write_rule(edit).unwrap();
    let saved = store.read_mod(package.name()).unwrap();
    let file: serde_json::Value =
        serde_json::from_str(&saved.files["models/provider.json"]).unwrap();
    assert_eq!(file["models"][0]["context_window"], 8192);
    assert_eq!(
        file["models"][1],
        json!({"name":"vision","context_window":"1m","config":{"vendor":true}})
    );
}

#[test]
fn preview_reads_the_context_for_the_same_revision_as_the_rule() {
    let (temp, store) = setup(
        r#"{"provider":"first","base_url":"url","adapter":"openai_completion","api_key":"key","models":[{"name":"chat"}]}"#,
    );
    let path = temp.path().join("mods/demo/models/provider.json");
    write(
        &path,
        r#"{"provider":"second","base_url":"url","adapter":"openai_completion","api_key":"key","models":[{"name":"chat"}]}"#,
    );
    let editor = ModelEditor::new(&store);
    let mut change = editor.read_rule(chat()).unwrap();
    change.rule = Some(
        serde_json::from_value(json!({"kind":"compute","path":"provider","expr":"$ctx.provider"}))
            .unwrap(),
    );
    assert_eq!(
        editor.preview_rule(&change, json!({})).unwrap().after["provider"],
        "second"
    );
}
