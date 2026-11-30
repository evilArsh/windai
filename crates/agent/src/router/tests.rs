use super::*;
use crate::jobs::TaskContext;
use crate::tools::Spec;
use crate::tools::{BuiltinCaller, McpCaller, ModRuntime};
use crate::tree::event::Event;
use crate::tree::{Node, Phase};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wind_ai::{AdapterType, Content, Message, Model, Role, Tools};

fn capability(name: &str, description: &str) -> Route {
    Route::capability(
        name,
        description,
        Model::new(name, AdapterType::OpenAICompletion, "", ""),
    )
}

fn js(name: &str, module: &str, schema: Value) -> Route {
    Route::module(
        Spec {
            name: name.into(),
            description: module.into(),
            parameters: Some(schema.try_into().unwrap()),
        },
        module,
        name,
        Arc::new(Local),
    )
}

fn host() -> Router {
    let mut router = Router::new("main");
    router
        .replace(
            RouteSource::Host,
            vec![capability("main", "default"), capability("view", "host")],
        )
        .unwrap();
    router
}

#[test]
fn removing_a_source_restores_the_next_highest_candidate() {
    let mut router = host();
    let first = RouteSource::Mod("first".into());
    let second = RouteSource::Mod("second".into());
    router
        .replace(first.clone(), vec![js("view", "first", json!(true))])
        .unwrap();
    router
        .replace(second.clone(), vec![js("view", "second", json!(true))])
        .unwrap();
    router
        .replace(RouteSource::External, vec![capability("view", "external")])
        .unwrap();
    router
        .replace(first.clone(), vec![js("view", "new first", json!(true))])
        .unwrap();
    for (source, before) in [
        (RouteSource::External, "external"),
        (first, "new first"),
        (second, "second"),
    ] {
        assert_eq!(router.get("view").unwrap().description, before);
        router.replace(source, vec![]).unwrap();
    }
    assert_eq!(router.get("view").unwrap().description, "host");
}

#[test]
fn invalid_replacement_preserves_prior_group_and_default() {
    let mut router = host();
    let source = RouteSource::Mod("mod".into());
    router
        .replace(source.clone(), vec![js("known", "mod", json!(true))])
        .unwrap();
    for routes in [
        vec![js("main", "mod", json!(true))],
        vec![js("new", "mod", json!(true)), js("new", "mod", json!(true))],
        vec![capability("invalid", "mod")],
        vec![js("bad.name", "mod", json!(true))],
        vec![js("bad_schema", "mod", json!({"type": 42}))],
    ] {
        assert!(router.replace(source.clone(), routes).is_err());
        assert!(router.get("known").is_some());
        assert!(router.get("new").is_none());
        assert!(router.get("main").unwrap().is_capability());
    }
    let mut blank = capability("chat", "chat");
    blank.description = "  ".into();
    assert!(router.replace(RouteSource::Host, vec![blank]).is_err());
    assert!(router.replace(RouteSource::Host, vec![]).is_err());
    assert!(
        router
            .replace(RouteSource::External, vec![js("js", "mod", json!(true))])
            .is_err()
    );
    assert!(
        router
            .replace(RouteSource::Host, vec![js("main", "mod", json!(true))])
            .is_err()
    );
}

#[test]
fn sorted_declarations_enforce_local_schema_references_and_option_flags() {
    let mut router = host();
    let mut hidden = js("view", "mod", json!(true));
    hidden.visible = false;
    let mut echo = js(
        "echo",
        "mod",
        json!({"$defs":{"input":{"type":"integer"}},"$ref":"#/$defs/input"}),
    );
    echo.fork = true;
    echo.approval = true;
    echo.mode = false;
    router
        .replace(RouteSource::Mod("mod".into()), vec![hidden, echo])
        .unwrap();
    let tools = router.tools();
    assert_eq!(
        tools
            .iter()
            .map(|Tools::Function(tool)| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["echo", "main"]
    );
    let Tools::Function(tool) = &tools[0];
    let validator = jsonschema::validator_for(tool.parameters.as_ref().unwrap()).unwrap();
    assert!(validator.is_valid(&json!({"params":3,"fork":false})));
    assert!(validator.is_valid(&json!({"params":3,"approval":true})));
    for invalid in [
        json!({}),
        json!({"params":null}),
        json!({"params":3,"mode":"sync"}),
        json!({"params":3,"fork":null}),
        json!({"params":3,"approval":null}),
    ] {
        assert!(!validator.is_valid(&invalid));
    }
    let route = router.get("echo").unwrap();
    assert!(route.validate_params(&json!(3)).is_ok());
    assert!(route.validate_params(&json!("text")).is_err());
    let Tools::Function(chat) = &tools[1];
    let validator = jsonschema::validator_for(chat.parameters.as_ref().unwrap()).unwrap();
    assert!(
        validator.is_valid(&json!({"params":[{"kind":"text","content":"go"}],"approval":true}))
    );
    assert!(!validator.is_valid(&json!({"params":[]})));
}

struct Remote;

#[async_trait::async_trait]
impl McpCaller for Remote {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        Ok(json!([name, arguments]))
    }

    async fn list_tools(&self) -> Result<Vec<Spec>> {
        Ok(vec![Spec {
            name: "read".into(),
            description: String::new(),
            parameters: None,
        }])
    }
}

struct Discovery(bool);

#[async_trait::async_trait]
impl McpCaller for Discovery {
    async fn call(&self, _name: &str, _arguments: Value) -> Result<Value> {
        panic!("unexpected tool execution during discovery")
    }

    async fn list_tools(&self) -> Result<Vec<Spec>> {
        if self.0 {
            Ok(vec![])
        } else {
            Err(CoreError::ResourcesClosed)
        }
    }
}

#[tokio::test]
async fn failed_discovery_does_not_mean_no_exported_tools() {
    assert!(matches!(
        Route::discover_mcp(Arc::new(Discovery(false))).await,
        Err(CoreError::ResourcesClosed)
    ));
    assert!(
        Route::discover_mcp(Arc::new(Discovery(true)))
            .await
            .unwrap()
            .is_empty()
    );
}

struct Local;

#[async_trait::async_trait]
impl ModRuntime for Local {
    async fn call(&self, module: &str, function: &str, arguments: Value) -> Result<Value> {
        Ok(json!([module, function, arguments]))
    }
}

#[async_trait::async_trait]
impl BuiltinCaller for Local {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "echo arguments"
    }
    fn parameters(&self) -> Option<Value> {
        Some(json!({"type": "integer"}))
    }
    async fn call(&self, arguments: Value) -> Result<Value> {
        Ok(arguments)
    }
}

#[tokio::test]
async fn builtin_and_js_execute_the_same_business_arguments_after_override() {
    let mut router = Router::new("main");
    router
        .replace(
            RouteSource::Host,
            vec![
                capability("main", "default"),
                Route::builtin(Arc::new(Local)),
            ],
        )
        .unwrap();
    let source = RouteSource::Mod("mod".into());
    let entry = Route::module(
        Spec {
            name: "echo".into(),
            description: String::new(),
            parameters: Some(json!({"type":"integer"}).try_into().unwrap()),
        },
        "local",
        "invoke",
        Arc::new(Local),
    );
    router.replace(source.clone(), vec![entry]).unwrap();
    let mut router = Arc::new(router);
    assert!(
        matches!(execute(&router, "echo", json!(4)).await, Event::Completed { result, .. } if result.content == [Content::new_tool_result("id", json!(["local", "invoke", 4]))])
    );
    Arc::make_mut(&mut router).replace(source, vec![]).unwrap();
    assert!(
        matches!(execute(&router, "echo", json!(4)).await, Event::Completed { result, .. } if result.content == [Content::new_tool_result("id", json!(4))])
    );
    assert!(
        router
            .build(&node("echo", "id", stored("echo", Value::Null)))
            .is_err()
    );
}

fn stored(name: &str, params: Value) -> Vec<Message> {
    vec![Message::new(
        Role::User,
        vec![Content::ToolCallReq {
            call_id: "id".into(),
            call_name: name.into(),
            call_arguments: Some(params.to_string()),
        }],
    )]
}

fn node(route: &str, task_id: &str, input: Vec<Message>) -> Node {
    Node {
        id: 1,
        parent: None,
        children: Vec::new(),
        route: Some(route.into()),
        phase: Phase::Running,
        job: None,
        detached: false,
        task_id: Some(task_id.into()),
        task_pending: input,
        contexts: Vec::new(),
        pending: Vec::new(),
        result: None,
        delivered: false,
        error: None,
    }
}

#[test]
fn restored_tool_input_cannot_launch_its_replacement_capability() {
    let mut router = Arc::new(host());
    let source = RouteSource::Mod("module".into());
    Arc::make_mut(&mut router)
        .replace(source.clone(), vec![js("view", "module", json!(true))])
        .unwrap();
    let view = node("view", "id", stored("view", json!(null)));
    assert!(router.build(&view).is_ok());
    Arc::make_mut(&mut router).replace(source, vec![]).unwrap();
    assert!(router.build(&view).is_err());
}

#[test]
fn restored_capability_continuation_cannot_launch_its_replacement_tool() {
    let mut router = Arc::new(host());
    let mut continuation = stored("view", json!({"params": null}));
    continuation[0].role = Role::Assistant;
    continuation.push(Message::new(
        Role::Tool,
        vec![Content::new_tool_result("id", json!(true))],
    ));
    let view = node("view", "id", continuation);
    assert!(router.build(&view).is_ok());
    Arc::make_mut(&mut router)
        .replace(
            RouteSource::Mod("module".into()),
            vec![js("view", "module", json!(true))],
        )
        .unwrap();
    assert!(router.build(&view).is_err());
}

async fn execute(router: &Arc<Router>, name: &str, params: Value) -> Event {
    let (sender, mut receiver) = mpsc::channel(1);
    let task = router
        .build(&node(name, "id", stored(name, params)))
        .unwrap();
    task.run(
        TaskContext {
            node: 3,
            job: 7,
            cancel: CancellationToken::new(),
        },
        sender,
    )
    .await;
    receiver.recv().await.unwrap()
}

#[tokio::test]
async fn one_mod_owns_mcp_and_js_and_uses_the_registered_remote_name() {
    let mut router = host();
    let source = RouteSource::Mod("module".into());
    let mut discovered = Route::discover_mcp(Arc::new(Remote)).await.unwrap();
    discovered[0].name = "alias".into();
    discovered.push(js("view", "module", json!(true)));
    router.replace(source.clone(), discovered).unwrap();
    let mut duplicate = Route::discover_mcp(Arc::new(Remote)).await.unwrap();
    duplicate.push(js("read", "module", json!(true)));
    assert!(router.replace(source.clone(), duplicate).is_err());
    assert!(
        router
            .replace(
                source.clone(),
                vec![js("bad", "module", json!({"type":"bad"}))]
            )
            .is_err()
    );
    let mut router = Arc::new(router);
    let nested = json!({"params":"file.txt"});
    assert!(
        matches!(execute(&router, "alias", nested.clone()).await, Event::Completed { node:3, job:7, result, plan } if plan.calls.is_empty() && result == Message::new(Role::Tool, vec![Content::new_tool_result("id", json!(["read", nested]))]))
    );
    assert!(
        matches!(execute(&router, "view", Value::Null).await, Event::Completed { node:3, job:7, result, plan } if plan.calls.is_empty() && result == Message::new(Role::Tool, vec![Content::new_tool_result("id", json!(["module", "view", Value::Null]))]))
    );
    assert!(
        router
            .build(&node("view", "id", stored("alias", Value::Null)))
            .is_err()
    );
    assert!(
        router
            .build(&node("read", "id", stored("read", Value::Null)))
            .is_err()
    );
    Arc::make_mut(&mut router).replace(source, vec![]).unwrap();
    assert!(router.get("alias").is_none());
    assert!(router.get("view").unwrap().is_capability());
}
