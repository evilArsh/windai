use agent::context::ModelId;
use agent::error::CoreError;
use agent::router::CatalogQuery;
use agent::tools::{AgentTools, SessionIdentity};
use futures::StreamExt;
use module::{ModFiles, ModelRule};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::Instant;
use tools::{CallCtx, Extensions, ToolChunk, ToolError, ToolHost, ToolRequest, tool, tool_router};
use topic::{Allocator, ModName, ModelKey, RuleExample, SessionKey, TopicError};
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

fn demo() -> ModName {
    ModName {
        name: "demo".into(),
    }
}

fn draft() -> ModFiles {
    ModFiles {
        name: demo().name,
        revision: None,
        files: [
            (
                "mod.json".into(),
                json!({"name":"demo","version":1}).to_string(),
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

fn chat() -> ModelKey {
    ModelKey {
        source: "demo".into(),
        model: "chat".into(),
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
    let mut app = Allocator::open_with_hosts(dirs.clone(), Default::default(), [host]).unwrap();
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
    topic.enable_mod("demo").await.unwrap();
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

#[tokio::test]
async fn application_hosts_cannot_shadow_builtin_or_other_application_hosts() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let plain = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let host: Arc<dyn ToolHost> = Arc::new(Application);
    for (expected, hosts) in [
        ("application", vec![host.clone(), host]),
        ("nodes", vec![Arc::new(AgentTools)]),
        ("mods", vec![Arc::new(plain.modules())]),
    ] {
        assert!(matches!(
            Allocator::open_with_hosts(dirs.clone(), Default::default(), hosts),
            Err(TopicError::Agent(CoreError::ToolNameConflict { name })) if name == expected
        ));
    }
    plain.shutdown().await;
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
    let installed = call(&modules, "rescan", json!({})).await.unwrap();
    assert_eq!(installed[0]["name"], "demo");
    let issues = call(&modules, "diagnostics", json!({})).await.unwrap();
    assert_eq!(issues, json!(modules.diagnostics().unwrap()));
    assert_eq!(issues[0]["path"], "demo/models/example.json");
    assert_eq!(issues[0]["retained_previous"], true);
    assert!(!issues.to_string().contains("private-malformed-data"));
    app.shutdown().await;
}

#[tokio::test]
async fn installed_mods_notify_the_catalog_and_apply_only_to_enabled_topics() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let first = app.create_topic("work", tmp.path()).await.unwrap();
    let second = app.create_topic("other", tmp.path()).await.unwrap();
    let scope = first.scope();
    let modules = app.modules();
    let mut changes = app.subscribe_catalog();
    let draft = draft();
    let preview = modules.preview_mod(draft.clone()).await.unwrap();
    assert_eq!(preview.info.name, "demo");
    assert!(!changes.has_changed().unwrap());
    assert!(app.list().is_empty());
    call(&modules, "install", json!(draft)).await.unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert_eq!(first.snapshot().await.unwrap().installed, [preview.info]);
    assert!(scope.inspect().await.unwrap().mods.is_empty());
    assert!(second.snapshot().await.unwrap().models.is_empty());

    call(&scope, "enable_mod", json!({"name":"demo"}))
        .await
        .unwrap();
    second.enable_mod("demo").await.unwrap();
    let mut change = modules.read_mod(demo()).await.unwrap();
    let file = "models/example.json";
    let mut provider: Value = serde_json::from_str(&change.files[file]).unwrap();
    provider["api_key"] = json!("test-private-key");
    provider["models"] = json!([{"name":"chat","context_window":"1m"},{"name":"extra"}]);
    change.files = [(file.to_owned(), provider.to_string())].into();
    let preview = call(&modules, "preview_mod", json!(change)).await.unwrap();
    assert_eq!(preview["usable_llms"], json!(["chat", "extra"]));
    assert!(!preview.to_string().contains("test-private-key"));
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
        !call(&modules, "read_mod", json!({"name":"demo"}))
            .await
            .unwrap()
            .to_string()
            .contains("test-private-key")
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
    scope.disable_mod(demo()).await.unwrap();
    assert!(dirs.mod_root("demo").join(file).exists());
    assert_eq!(modules.rescan().await.unwrap().len(), 1);
    assert!(first.snapshot().await.unwrap().models.is_empty());
    assert_eq!(second.snapshot().await.unwrap().models.len(), 2);
    app.close_topic("work").await.unwrap();
    let reopened = app.open_topic("work").await.unwrap();
    assert!(reopened.snapshot().await.unwrap().models.is_empty());
    reopened.scope().enable_mod(demo()).await.unwrap();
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
async fn rules_round_trip_between_typed_calls_tools_and_the_shared_provider() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let modules = app.modules();
    modules.install(draft()).await.unwrap();
    let mut draft = modules.read_rule(chat()).await.unwrap();
    assert!(draft.rule.is_none());
    draft.rule = Some(json!({"kind":"set","path":"temperature","value":0.4}));
    call(&modules, "validate_rule", json!(draft)).await.unwrap();
    let preview = modules
        .preview_rule(RuleExample {
            change: draft.clone(),
            body: json!({"temperature":0.2}),
        })
        .await
        .unwrap();
    assert_eq!(preview.before["temperature"], 0.2);
    assert_eq!(preview.after["temperature"], 0.4);
    assert!(modules.read_rule(chat()).await.unwrap().rule.is_none());
    call(&modules, "write_rule", json!(draft)).await.unwrap();
    let mut current: ModelRule = serde_json::from_value(
        call(
            &modules,
            "read_rule",
            json!({"source":"demo","model":"chat"}),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(current.rule, draft.rule);
    assert!(modules.write_rule(draft).await.is_err());
    let path = dirs.mod_root("demo").join("models/example.json");
    let disk = fs::read(&path).unwrap();
    let mut missing = json!(current);
    missing.as_object_mut().unwrap().remove("rule");
    assert!(call(&modules, "write_rule", missing).await.is_err());
    current.rule = Some(json!({"kind":"bad"}));
    assert!(call(&modules, "write_rule", json!(current)).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), disk);
    current.rule = Some(json!([{"kind":"remove","path":"temperature"}]));
    modules.write_rule(current.clone()).await.unwrap();
    let mut delete = modules.read_rule(chat()).await.unwrap();
    assert_eq!(delete.rule, current.rule);
    delete.rule = None;
    call(&modules, "write_rule", json!(delete)).await.unwrap();
    call(&modules, "rescan", json!({})).await.unwrap();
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
    let scope = first.scope();
    let status = call(&scope, "create_session", json!({"id":"secondary"}))
        .await
        .unwrap();
    assert_eq!(status["open"], true);
    assert_eq!(status["busy"], false);
    assert!(
        scope
            .create_session(SessionKey {
                id: "secondary".into()
            })
            .await
            .is_err()
    );
    let list = call(&scope, "sessions", json!({})).await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("private"));
    for name in [
        "open_session",
        "session_status",
        "session_history",
        "close_session",
    ] {
        assert!(
            call(&scope, name, json!({"id":"private"})).await.is_err(),
            "{name}"
        );
        assert!(
            call(&scope, name, json!({"id":"../other/private"}))
                .await
                .is_err(),
            "{name}"
        );
    }
    assert!(
        call(&scope, "close_session", json!({"id":"primary"}))
            .await
            .is_err()
    );
    call(&scope, "close_session", json!({"id":"secondary"}))
        .await
        .unwrap();
    assert!(first.active_session("secondary").await.unwrap().is_none());
    assert!(first.active_session("primary").await.unwrap().is_some());
    assert!(other.active_session("private").await.unwrap().is_some());
    let key = || SessionKey {
        id: "secondary".into(),
    };
    assert!(!scope.session_status(key()).await.unwrap().open);
    assert!(scope.open_session(key()).await.unwrap().open);
    assert_eq!(
        call(&scope, "session_history", json!({"id":"secondary"}))
            .await
            .unwrap(),
        json!([])
    );
    app.shutdown().await;
}
