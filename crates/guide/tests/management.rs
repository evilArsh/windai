use agent::context::ModelId;
use agent::error::CoreError;
use agent::router::CatalogQuery;
use agent::tools::SessionIdentity;
use futures::StreamExt;
use guide::{AgentTools, AppRegistry, TopicTools};
use module::ModFiles;
use module_models::{ModelKey, ModelRule};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::Instant;
use tools::{CallCtx, Extensions, ToolChunk, ToolError, ToolHost, ToolRequest, tool, tool_router};
use topic::Allocator;
use utils::dirs::AppDirs;

async fn call(host: &dyn ToolHost, name: &str, arguments: Value) -> Result<Value, ToolError> {
    let tool = host
        .list_tools()
        .into_iter()
        .find(|tool| tool.tool_name == name)
        .expect("declared tool");
    let request = ToolRequest {
        source: tool.source,
        server_name: tool.server_name,
        tool_name: name.to_owned(),
        arguments,
    };
    let mut extensions = Extensions::default();
    extensions.insert(Arc::new(SessionIdentity {
        topic_id: "work".into(),
        session_id: "primary".into(),
    }));
    let ctx = CallCtx {
        extensions,
        node: 2,
        call_id: "test".into(),
        cancel: Default::default(),
        deadline: Instant::now() + Duration::from_secs(10),
    };
    host.prepare(&request)?;
    let mut stream = host.call(request, ctx);
    let ToolChunk::Finish(value) = stream.next().await.expect("tool result")? else {
        panic!("expected a single result");
    };
    assert!(stream.next().await.is_none());
    Ok(value)
}

fn chat() -> ModelKey {
    ModelKey {
        source: "demo".into(),
        model: "chat".into(),
    }
}

fn draft() -> ModFiles {
    ModFiles {
        name: "demo".into(),
        revision: None,
        files: [
            (
                "mod.json".into(),
                json!({"name":"demo","version":"1","default_enabled":false}).to_string(),
            ),
            (
                "models/example.json".into(),
                json!({
                    "provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
                    "models":[{"name":"chat"}]
                })
                .to_string(),
            ),
        ]
        .into(),
    }
}

struct Application;

#[tool_router(host, source = "application")]
impl Application {
    #[tool(description = "Read application help.")]
    fn help(&self) -> &'static str {
        "Application help"
    }
}

#[tokio::test]
async fn application_hosts_survive_router_updates_but_are_not_saved_with_topics() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let host: Arc<dyn ToolHost> = Arc::new(Application);
    let mut registry = AppRegistry::builtin(module_builtin::registry()).unwrap();
    registry.register_host(host).unwrap();
    let (mut app, _) = registry.open(dirs.clone(), Default::default()).unwrap();
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let session = topic.open_session("first").await.unwrap();
    let query = CatalogQuery {
        host_source: Some("application".into()),
        ..Default::default()
    };
    let initial = session.router().await.unwrap();
    let catalog = initial.catalog(&query);
    assert_eq!(catalog.tools.len(), 1);
    assert_eq!(catalog.tools[0].id.tool_name, "help");
    assert!(catalog.hosts.iter().any(|name| name == "nodes"));
    assert!(catalog.hosts.iter().any(|name| name == "topic"));

    app.modules().install(draft()).await.unwrap();
    topic.set_mod_enabled("demo", true).await.unwrap();
    let refreshed = session.router().await.unwrap();
    assert!(!Arc::ptr_eq(&initial, &refreshed));
    assert_eq!(refreshed.catalog(&query).tools.len(), 1);
    app.shutdown().await;

    let mut plain = Allocator::open(dirs, Default::default()).unwrap();
    let topic = plain.open_topic("work").await.unwrap();
    let session = topic.open_session("first").await.unwrap();
    assert!(
        session
            .router()
            .await
            .unwrap()
            .catalog(&query)
            .tools
            .is_empty()
    );
    plain.shutdown().await;
}

#[test]
fn application_hosts_cannot_shadow_builtin_or_other_application_hosts() {
    let mut registry = AppRegistry::builtin(module_builtin::registry()).unwrap();
    registry.register_host(Arc::new(Application)).unwrap();
    assert!(matches!(
        registry.register_source("guide", |_, _| Arc::new(Application)),
        Err(CoreError::ToolNameConflict { name }) if name == "guide"
    ));
    for (expected, host) in [
        ("application", Arc::new(Application) as Arc<dyn ToolHost>),
        ("nodes", Arc::new(AgentTools)),
    ] {
        assert!(
            matches!(registry.register_host(host),Err(CoreError::ToolNameConflict{name}) if name==expected)
        );
    }
}

#[tokio::test]
async fn catalog_tools_report_failed_scans_without_exposing_the_input() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let modules = app.modules();
    modules.install(draft()).await.unwrap();
    fs::write(
        dirs.mod_root("demo").join("models/example.json"),
        r#"{"adapter":"private-malformed-data"}"#,
    )
    .unwrap();
    let installed = modules.rescan().await.unwrap();
    assert_eq!(installed[0].name(), "demo");
    let issues = modules.diagnostics().unwrap();
    assert_eq!(
        serde_json::to_value(&issues[0]).unwrap()["mod_name"],
        "demo"
    );
    assert_eq!(issues[0].resource_type, "models");
    assert!(!issues[0].reason.contains("private-malformed-data"));
    app.shutdown().await;
}

#[tokio::test]
async fn invalid_targets_cannot_change_the_topics_selection() {
    let tmp = TempDir::new().unwrap();
    let mut app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
    app.modules().install(draft()).await.unwrap();
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let scope = TopicTools(Arc::downgrade(&topic));
    call(&scope, "enable_mod", json!("demo")).await.unwrap();
    for (tool, args) in [
        ("disable_mod", json!({"name":"demo"})),
        ("disable_mod", json!("../demo")),
        (
            "set_model_enabled",
            json!({"source":"demo","model":"chat","enabled":false,"extra":true}),
        ),
        (
            "set_model_enabled",
            json!({"source":"demo","name":"chat","enabled":false}),
        ),
    ] {
        assert!(matches!(
            call(&scope, tool, args).await,
            Err(ToolError::Denied(_))
        ));
    }
    let state = topic.snapshot().await.unwrap();
    assert!(state.enabled_mods.contains("demo"));
    assert!(matches!(state.models.as_slice(), [model] if model.enabled));
    app.shutdown().await;
}

#[tokio::test]
async fn installed_mods_notify_the_catalog_and_apply_only_to_enabled_topics() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let first = app.create_topic("work", tmp.path()).await.unwrap();
    let second = app.create_topic("other", tmp.path()).await.unwrap();
    let scope = TopicTools(Arc::downgrade(&first));
    let modules = app.modules();
    let mut changes = app.subscribe_catalog();
    let draft = draft();
    let preview = modules.preview_mod(draft.clone()).await.unwrap();
    assert_eq!(preview.manifest.name, "demo");
    let report = serde_json::to_value(&preview).unwrap();
    assert_eq!(report["manifest"]["name"], "demo");
    assert_eq!(
        report["target"],
        json!(dirs.mods_root().canonicalize().unwrap().join("demo"))
    );
    assert!(report.get("info").is_none());
    assert!(!changes.has_changed().unwrap());
    assert!(app.list().is_empty());
    modules.install(draft).await.unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    let installed = &first.snapshot().await.unwrap().installed;
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].root(), preview.target);
    assert_eq!(installed[0].manifest(), &preview.manifest);
    assert!(scope.inspect().await.unwrap().mods.is_empty());
    assert!(second.snapshot().await.unwrap().models.is_empty());

    call(&scope, "enable_mod", json!("demo")).await.unwrap();
    second.set_mod_enabled("demo", true).await.unwrap();
    let mut change = modules.read_mod("demo".into()).await.unwrap();
    let file = "models/example.json";
    let mut provider: Value = serde_json::from_str(&change.files[file]).unwrap();
    provider["api_key"] = json!("test-private-key");
    provider["models"] = json!([{"name":"chat","context_window":"1m"},{"name":"extra"}]);
    change.files = [(file.to_owned(), provider.to_string())].into();
    let preview = modules.preview_mod(change.clone()).await.unwrap();
    assert!(
        preview
            .files
            .iter()
            .any(|path| path == "models/example.json")
    );
    assert!(
        !serde_json::to_string(&preview)
            .unwrap()
            .contains("test-private-key")
    );
    assert_eq!(scope.inspect().await.unwrap().models.len(), 1);
    modules.update(change.clone()).await.unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert!(modules.update(change).await.is_err());
    assert!(!changes.has_changed().unwrap());
    let visible = call(&scope, "inspect", json!({})).await.unwrap();
    assert_eq!(visible["models"].as_array().unwrap().len(), 2);
    assert!(!visible.to_string().contains("test-private-key"));
    assert!(
        modules
            .read_mod("demo".into())
            .await
            .unwrap()
            .files
            .get(file)
            .is_some_and(|contents| contents.contains("test-private-key"))
    );
    call(
        &scope,
        "set_model_enabled",
        json!({"source":"demo","model":"chat","enabled":false}),
    )
    .await
    .unwrap();
    first
        .set_model_enabled(
            ModelId {
                source: "demo".into(),
                name: "extra".into(),
            },
            false,
        )
        .await
        .unwrap();
    assert!(
        first
            .snapshot()
            .await
            .unwrap()
            .models
            .iter()
            .all(|m| !m.enabled)
    );
    assert!(
        second
            .snapshot()
            .await
            .unwrap()
            .models
            .iter()
            .all(|m| m.enabled)
    );
    first
        .set_model_enabled(
            ModelId {
                source: "demo".into(),
                name: "extra".into(),
            },
            true,
        )
        .await
        .unwrap();
    call(&scope, "disable_mod", json!("demo")).await.unwrap();
    assert!(dirs.mod_root("demo").join(file).exists());
    assert_eq!(modules.rescan().await.unwrap().len(), 1);
    assert!(first.snapshot().await.unwrap().models.is_empty());
    assert_eq!(second.snapshot().await.unwrap().models.len(), 2);
    app.close_topic("work").await.unwrap();
    let reopened = app.open_topic("work").await.unwrap();
    assert!(call(&scope, "enable_mod", json!("demo")).await.is_err());
    drop(first);
    assert!(matches!(
        scope.inspect().await,
        Err(topic::TopicError::Closed)
    ));
    assert!(reopened.snapshot().await.unwrap().models.is_empty());
    call(
        &TopicTools(Arc::downgrade(&reopened)),
        "enable_mod",
        json!("demo"),
    )
    .await
    .unwrap();
    let snapshot = reopened.snapshot().await.unwrap();
    assert!(
        snapshot
            .models
            .iter()
            .all(|m| m.enabled == (m.id.name == "extra"))
    );
    app.shutdown().await;
}

#[tokio::test]
async fn rules_round_trip_between_typed_calls_and_the_shared_provider() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let modules = app.modules();
    modules.install(draft()).await.unwrap();
    let mut draft = modules.read_rule(chat()).await.unwrap();
    assert!(draft.rule.is_none());
    draft.rule = Some(
        serde_json::from_value(json!({"kind":"set","path":"temperature","value":0.4})).unwrap(),
    );
    modules.validate_rule(draft.clone()).await.unwrap();
    let preview = modules
        .preview_rule(draft.clone(), json!({"temperature":0.2}))
        .await
        .unwrap();
    assert_eq!(preview.before["temperature"], 0.2);
    assert_eq!(preview.after["temperature"], 0.4);
    assert!(modules.read_rule(chat()).await.unwrap().rule.is_none());
    modules.write_rule(draft.clone()).await.unwrap();
    let mut current: ModelRule = modules.read_rule(chat()).await.unwrap();
    assert_eq!(current.rule, draft.rule);
    assert!(modules.write_rule(draft).await.is_err());
    let path = dirs.mod_root("demo").join("models/example.json");
    let disk = fs::read(&path).unwrap();
    current.rule =
        Some(serde_json::from_value(json!({"kind":"compute","path":"x","expr":"("})).unwrap());
    assert!(modules.write_rule(current.clone()).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), disk);
    current.rule =
        Some(serde_json::from_value(json!([{"kind":"remove","path":"temperature"}])).unwrap());
    modules.write_rule(current.clone()).await.unwrap();
    let mut delete = modules.read_rule(chat()).await.unwrap();
    assert_eq!(delete.rule, current.rule);
    delete.rule = None;
    modules.write_rule(delete).await.unwrap();
    modules.rescan().await.unwrap();
    assert!(modules.read_rule(chat()).await.unwrap().rule.is_none());
    let provider: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(provider["models"][0].get("rule").is_none());
    app.shutdown().await;
}

#[tokio::test]
async fn session_tools_stay_in_their_topic_and_cannot_close_the_caller() {
    let tmp = TempDir::new().unwrap();
    let mut app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
    let first = app.create_topic("work", tmp.path()).await.unwrap();
    let other = app.create_topic("other", tmp.path()).await.unwrap();
    first.create_session("primary").await.unwrap();
    other.create_session("private").await.unwrap();
    let scope = TopicTools(Arc::downgrade(&first));
    let status = call(&scope, "create_session", json!("secondary"))
        .await
        .unwrap();
    assert_eq!(status["open"], true);
    assert_eq!(status["busy"], false);
    assert!(scope.create_session("secondary".into()).await.is_err());
    let list = call(&scope, "sessions", json!({})).await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("private"));
    for id in ["private", "../other/private"] {
        for name in ["open_session", "session_status", "close_session"] {
            assert!(call(&scope, name, json!(id)).await.is_err(), "{name}");
        }
        assert!(
            call(&scope, "session_history", json!({"id":id}))
                .await
                .is_err()
        );
    }
    assert!(
        call(&scope, "close_session", json!("primary"))
            .await
            .is_err()
    );
    call(&scope, "close_session", json!("secondary"))
        .await
        .unwrap();
    assert!(first.active_session("secondary").await.unwrap().is_none());
    assert!(first.active_session("primary").await.unwrap().is_some());
    assert!(other.active_session("private").await.unwrap().is_some());
    assert!(!scope.session_status("secondary".into()).await.unwrap().open);
    assert!(scope.open_session("secondary".into()).await.unwrap().open);
    assert_eq!(
        call(&scope, "session_history", json!({"id":"secondary"}))
            .await
            .unwrap(),
        json!([])
    );
    app.shutdown().await;
}
