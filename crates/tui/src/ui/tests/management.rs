use super::*;
use crate::backend::EditReply;
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;
use topic::{Allocator, Modules, TopicHandle};
use utils::dirs::AppDirs;

fn app_registry() -> guide::AppRegistry {
    guide::AppRegistry::builtin(module_builtin::registry()).unwrap()
}

async fn apply(app: &mut App, modules: &Modules, topic: &TopicHandle, action: Action) {
    let Action::Request(Request::Edit(edit)) = action else {
        panic!("expected edit, got {action:?}")
    };
    let result = edit
        .run(modules.clone(), topic, app_registry().guides())
        .await;
    if let Err(error) = &result {
        panic!("edit failed: {error}");
    }
    app.update(Update::Edited(result.map_err(|error| error.to_string())));
}

async fn expect_edit_error(
    app: &mut App,
    modules: &Modules,
    topic: &TopicHandle,
    action: Action,
    reason: &str,
) {
    let Action::Request(Request::Edit(edit)) = action else {
        panic!("expected edit, got {action:?}")
    };
    let error = edit
        .run(modules.clone(), topic, app_registry().guides())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains(reason), "{error}");
    app.update(Update::Edited(Err(error)));
    assert!(app.management.is_some());
}

async fn refresh(app: &mut App, topic: &TopicHandle) {
    let snapshot = topic.snapshot().await.unwrap();
    app.update(Update::Resources(Catalog { snapshot }, Refresh::Sync));
    draw(app, 100, 36);
}

fn confirm(app: &mut App) -> Action {
    key(app, KeyCode::Left);
    key(app, KeyCode::Enter)
}

fn contains_text(app: &mut App, text: &str) {
    let frame = draw(app, 100, 36);
    assert!(
        (0..36).any(|row| line(&frame, row).contains(text)),
        "missing {text}"
    );
}

#[tokio::test]
async fn edit_mod_and_rule_preview_then_confirm_or_keep_the_original() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    key(&mut app, KeyCode::F(2));
    key(&mut app, KeyCode::Char('n'));
    app.event(Event::Paste("demo".into()));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    let action = key(&mut app, KeyCode::F(1));
    apply(&mut app, &modules, &topic, action).await;
    contains_text(&mut app, "Mod format");
    assert_eq!(confirm(&mut app), Action::None);
    key(&mut app, KeyCode::Esc);
    contains_text(&mut app, "mod.json");
    ctrl(&mut app, 'n');
    app.event(Event::Paste("models/example.json".into()));
    key(&mut app, KeyCode::Enter);
    app.event(Event::Paste(
        json!({
            "provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
            "models":[{"name":"chat"}]
        })
        .to_string(),
    ));
    ctrl(&mut app, 'n');
    app.event(Event::Paste("prompts/demo.md".into()));
    key(&mut app, KeyCode::Enter);
    app.event(Event::Paste("First revision".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    contains_text(&mut app, "Changed files");
    let dir = dirs.mod_root("demo");
    assert!(!dir.exists());
    let action = confirm(&mut app);
    apply(&mut app, &modules, &topic, action).await;
    assert!(app.management.is_none());
    assert_eq!(app.notice.as_ref().unwrap().text, "Saved");
    let file = dir.join("prompts/demo.md");
    assert_eq!(fs::read_to_string(&file).unwrap(), "First revision");
    refresh(&mut app, &topic).await;

    let action = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, &topic, action).await;
    for _ in 0..2 {
        key(&mut app, KeyCode::Tab);
    }
    contains_text(&mut app, "prompts/demo.md");
    ctrl(&mut app, 'u');
    app.event(Event::Paste("Second revision".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    key(&mut app, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&file).unwrap(), "First revision");
    contains_text(&mut app, "Second revision");
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    let action = confirm(&mut app);
    apply(&mut app, &modules, &topic, action).await;
    assert_eq!(fs::read_to_string(&file).unwrap(), "Second revision");
    topic.set_mod_enabled("demo", true).await.unwrap();
    refresh(&mut app, &topic).await;
    key(&mut app, KeyCode::Tab);
    contains_text(&mut app, "demo/chat");
    let action = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, &topic, action).await;
    let action = key(&mut app, KeyCode::F(1));
    apply(&mut app, &modules, &topic, action).await;
    contains_text(&mut app, "Rule syntax");
    key(&mut app, KeyCode::Esc);
    contains_text(&mut app, "Rule JSON");
    ctrl(&mut app, 'u');
    app.event(Event::Paste("[".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Rule JSON");
    let error = serde_json::from_str::<Value>("[").unwrap_err().to_string();
    contains_text(&mut app, &error);
    ctrl(&mut app, 'u');
    app.event(Event::Paste(
        r#"[{"kind":"set","path":"temperature","value":0.6}]"#.into(),
    ));
    key(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'u');
    app.event(Event::Paste("[".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Sample request JSON");
    contains_text(&mut app, &error);
    ctrl(&mut app, 'u');
    app.event(Event::Paste(r#"{"model":"chat","messages":[]}"#.into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    contains_text(&mut app, "After");
    contains_text(&mut app, "temperature");
    let provider = dir.join("models/example.json");
    assert!(
        !fs::read_to_string(&provider)
            .unwrap()
            .contains("temperature")
    );
    let action = confirm(&mut app);
    apply(&mut app, &modules, &topic, action).await;
    assert!(
        fs::read_to_string(&provider)
            .unwrap()
            .contains("temperature")
    );
    assert_eq!(app.notice.as_ref().unwrap().text, "Saved");
    let action = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, &topic, action).await;
    ctrl(&mut app, 'u');
    app.event(Event::Paste("null".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    let action = confirm(&mut app);
    apply(&mut app, &modules, &topic, action).await;
    assert!(
        !fs::read_to_string(provider)
            .unwrap()
            .contains("temperature")
    );
    assert_eq!(app.notice.as_ref().unwrap().text, "Saved");
    allocator.shutdown().await;
}

#[test]
fn management_preserves_an_invalid_name_and_blocks_edits_while_waiting() {
    let mut app = App::default();
    key(&mut app, KeyCode::F(2));
    key(&mut app, KeyCode::Char('n'));
    app.event(Event::Paste("../invalid".into()));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    contains_text(&mut app, "Invalid Mod name");
    contains_text(&mut app, "../invalid");
    ctrl(&mut app, 'u');
    app.event(Event::Paste("demo".into()));
    key(&mut app, KeyCode::Enter);
    assert!(matches!(
        ctrl(&mut app, 's'),
        Action::Request(Request::Edit(_))
    ));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    app.update(Update::Edited(Err("mod already exists".to_owned())));
    contains_text(&mut app, "mod already exists");
    contains_text(&mut app, "demo");
    key(&mut app, KeyCode::Esc);
    assert!(app.management.is_none());
}

#[tokio::test]
async fn login_adds_models_to_one_mod_without_leaking_or_overwriting_credentials() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    assert_eq!(command(&mut app, "/login"), Action::None);
    contains_text(&mut app, "‹ OpenAI ›");
    contains_text(&mut app, "‹ openai_responses ›");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    contains_text(&mut app, "https://api.openai.com/v1");
    ctrl(&mut app, 'u');
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Invalid API URL");
    let base_url = "https://proxy.example.invalid/v1";
    app.event(Event::Paste(format!(" {base_url}\r\n")));
    key(&mut app, KeyCode::Tab);
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Model is required");
    app.event(Event::Paste("custom-model".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    contains_text(&mut app, "Invalid API key");
    let secret = "private-api-key";
    app.event(Event::Paste(format!(" {secret}\r\n")));
    let masked = |app: &mut App| {
        let frame = draw(app, 100, 36);
        assert!((0..36).all(|row| !line(&frame, row).contains(secret)));
    };
    masked(&mut app);
    contains_text(&mut app, "••••");
    for _ in 0..3 {
        key(&mut app, KeyCode::Up);
    }
    key(&mut app, KeyCode::Right);
    contains_text(&mut app, "‹ openai_completion ›");
    masked(&mut app);
    for _ in 0..3 {
        key(&mut app, KeyCode::Down);
    }
    let action = key(&mut app, KeyCode::Enter);
    assert!(!format!("{action:?}").contains(secret));
    apply(&mut app, &modules, &topic, action).await;
    masked(&mut app);
    contains_text(&mut app, "custom-model");
    contains_text(&mut app, base_url);
    contains_text(&mut app, "plain text");
    let dir = dirs.mod_root("quickstart");
    assert!(!dir.exists());
    let action = confirm(&mut app);
    assert!(!format!("{action:?}").contains(secret));
    apply(&mut app, &modules, &topic, action).await;
    assert!(app.management.is_none());
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 1);
    assert_eq!(app.catalog.snapshot.models[0].id.name, "custom-model");
    let provider = dir.join("models").join("provider.json");
    let bytes = fs::read(&provider).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["api_key"], secret);
    assert_eq!(value["provider"], "openai");
    assert_eq!(value["base_url"], base_url);
    assert_eq!(value["adapter"], "openai_completion");
    assert_eq!(value["models"][0]["name"], "custom-model");
    assert!(value["models"][0].get("context_window").is_none());
    assert_eq!(value["models"][0]["config"]["stream"], true);
    assert_eq!(value["models"][0]["rule"][0]["path"], "reason");
    assert!(!dir.join("prompts").exists() && !dir.join("skills").exists());
    command(&mut app, "/login");
    assert!(app.management.is_some());
    key(&mut app, KeyCode::Right);
    for _ in 0..3 {
        key(&mut app, KeyCode::Tab);
    }
    app.event(Event::Paste("second-model".into()));
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("second-key".into()));
    let action = key(&mut app, KeyCode::Enter);
    apply(&mut app, &modules, &topic, action).await;
    contains_text(&mut app, "second-model");
    masked(&mut app);
    assert_eq!(fs::read(&provider).unwrap(), bytes);
    assert_eq!(fs::read_dir(dir.join("models")).unwrap().count(), 1);
    key(&mut app, KeyCode::Esc);
    assert_eq!(fs::read_dir(dir.join("models")).unwrap().count(), 1);
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    let action = confirm(&mut app);
    assert!(!format!("{action:?}").contains("second-key"));
    apply(&mut app, &modules, &topic, action).await;
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 2);
    assert!(
        matches!(app.catalog.snapshot.installed.as_slice(), [package] if package.name() == "quickstart")
    );
    assert_eq!(fs::read(&provider).unwrap(), bytes);
    let second = fs::read_dir(dir.join("models"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path != &provider)
        .unwrap();
    let data: Value = serde_json::from_slice(&fs::read(second).unwrap()).unwrap();
    assert_eq!(data["api_key"], "second-key");
    assert_eq!(data["provider"], "deepseek");
    assert_eq!(data["base_url"], "https://api.deepseek.com");
    assert_eq!(data["models"][0]["name"], "second-model");
    command(&mut app, "/models");
    let frame = draw(&mut app, 86, 22);
    let body = app.popup.as_ref().unwrap().body;
    for (provider, model) in [("OpenAI", "custom-model"), ("DeepSeek", "second-model")] {
        let heading = body
            .rows()
            .find(|r| line(&frame, r.y).contains(provider))
            .unwrap();
        assert!(line(&frame, heading.y + 1).contains(model));
    }
    let next = allocator.create_topic("next", tmp.path()).await.unwrap();
    assert_eq!(next.snapshot().await.unwrap().models.len(), 2);
    allocator.shutdown().await;
}

#[tokio::test]
async fn login_protects_existing_models_and_rechecks_the_revision_on_confirm() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let dir = dirs.mod_root("quickstart");
    let models = dir.join("models");
    fs::create_dir_all(&models).unwrap();
    let manifest = r#"{"name":"quickstart","version":"3","default_enabled":false}"#;
    fs::write(dir.join("mod.json"), manifest).unwrap();
    let existing = r#"{"provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"old-key","models":[{"name":"existing"}]}"#;
    fs::write(models.join("provider.json"), existing).unwrap();
    let mut allocator = Allocator::open(dirs, Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 0);
    command(&mut app, "/login");
    for _ in 0..3 {
        key(&mut app, KeyCode::Tab);
    }
    app.event(Event::Paste("existing".into()));
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("new-key".into()));
    let action = ctrl(&mut app, 's');
    expect_edit_error(
        &mut app,
        &modules,
        &topic,
        action,
        "resource provider rejected candidate",
    )
    .await;
    assert_eq!(
        fs::read_to_string(models.join("provider.json")).unwrap(),
        existing
    );
    key(&mut app, KeyCode::Up);
    ctrl(&mut app, 'u');
    app.event(Event::Paste("another".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    let concurrent = existing.replace("existing", "concurrent");
    fs::write(models.join("provider-2.json"), &concurrent).unwrap();
    let action = confirm(&mut app);
    expect_edit_error(&mut app, &modules, &topic, action, "revision changed").await;
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, action).await;
    let action = confirm(&mut app);
    apply(&mut app, &modules, &topic, action).await;
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 3);
    assert_eq!(fs::read_to_string(dir.join("mod.json")).unwrap(), manifest);
    assert_eq!(
        fs::read_to_string(models.join("provider-2.json")).unwrap(),
        concurrent
    );
    assert_eq!(
        fs::read_to_string(models.join("provider.json")).unwrap(),
        existing
    );
    allocator.shutdown().await;
}

#[test]
fn login_click_focuses_then_cycles_the_adapter_or_provider() {
    let mut app = App::default();
    command(&mut app, "/login");
    let frame = draw(&mut app, 48, 14);
    let row = |name: &str| (0..14).find(|&y| line(&frame, y).contains(name)).unwrap();
    let provider = row("Provider");
    let adapter = row("Adapter");
    assert_eq!(adapter, row("‹ openai_responses ›"));
    assert!((0..14).all(|y| {
        let text = line(&frame, y);
        !text.contains("openai_completion") && !text.contains("deepseek_ocr")
    }));
    let x = (0..48)
        .find(|&x| frame[(x, adapter)].symbol() == "o")
        .unwrap();
    for (y, focus, value) in [
        (adapter, "› Adapter", "‹ openai_responses ›"),
        (adapter, "› Adapter", "‹ openai_completion ›"),
        (adapter, "› Adapter", "‹ deepseek_ocr ›"),
        (provider, "› Provider", "‹ OpenAI ›"),
        (provider, "› Provider", "‹ DeepSeek ›"),
    ] {
        mouse(&mut app, DOWN, x, y);
        let text = line(&draw(&mut app, 48, 14), y);
        assert!(text.contains(focus) && text.contains(value), "{text}");
    }
}

#[test]
fn setup_keeps_adapter_names_distinct_at_minimum_width() {
    let mut app = App::default();
    command(&mut app, "/login");
    let frame = draw(&mut app, 20, 14);
    let text = (0..14).map(|y| line(&frame, y)).collect::<String>();
    for label in [
        "Provider",
        "OpenAI",
        "Adapter",
        "openai_responses",
        "API URL",
        "https://api.open",
        "Model",
        "API key",
    ] {
        assert!(text.contains(label), "missing {label} in {text}");
    }
    assert!(line(&frame, 8).trim_matches(['│', ' ']).is_empty());
    key(&mut app, KeyCode::Tab);
    for (code, value) in [
        (KeyCode::Left, "‹ deepseek_ocr ›"),
        (KeyCode::Left, "openai_completion"),
        (KeyCode::Right, "‹ deepseek_ocr ›"),
        (KeyCode::Right, "openai_responses"),
    ] {
        key(&mut app, code);
        let frame = draw(&mut app, 20, 6);
        assert!(line(&frame, 3).contains("› Adapter"));
        assert_eq!(line(&frame, 4).trim_matches(['│', ' ']), value);
    }
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    app.event(Event::Paste("private-key".into()));
    let frame = draw(&mut app, 20, 6);
    let text = (0..6).map(|y| line(&frame, y)).collect::<String>();
    assert!(text.contains("API key") && text.contains("••••"));
    assert!(!text.contains("private-key"));
}

#[test]
fn changing_provider_restores_the_preset_and_clears_the_secret() {
    let mut app = App::default();
    command(&mut app, "/login");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("/custom".into()));
    contains_text(&mut app, "https://api.openai.com/v1/custom");
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("custom-model".into()));
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("private-key".into()));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Right);
    contains_text(&mut app, "‹ DeepSeek ›");
    contains_text(&mut app, "https://api.deepseek.com");
    contains_text(&mut app, "‹ openai_responses ›");
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Model is required");
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    app.event(Event::Paste("test-model".into()));
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Invalid API key");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Left);
    contains_text(&mut app, "‹ openai_responses ›");
    key(&mut app, KeyCode::Left);
    contains_text(&mut app, "‹ SiliconFlow ›");
    contains_text(&mut app, "‹ openai_completion ›");
    key(&mut app, KeyCode::Right);
    contains_text(&mut app, "‹ OpenAI ›");
    key(&mut app, KeyCode::Esc);
    assert!(app.management.is_none());
    assert!(app.editor.value.is_empty());
}

#[test]
fn login_reports_partial_failure_without_offering_to_save_again() {
    let mut app = App::default();
    command(&mut app, "/login");
    app.update(Update::Edited(Ok(EditReply::EnableFailed(
        "offline".into(),
    ))));
    assert!(app.management.is_none());
    let notice = app.notice.as_ref().unwrap();
    assert_eq!(notice.color, RED);
    assert_eq!(notice.text, "Saved. Activation failed · offline");
}

#[tokio::test]
async fn mod_editor_crlf() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    modules
        .install(module::ModFiles {
            name: "demo".into(),
            revision: None,
            files: [
                (
                    "mod.json".into(),
                    json!({"name":"demo","version":"1","default_enabled":false}).to_string(),
                ),
                ("prompts/demo.md".into(), "a\r\n中文\te\u{301}".into()),
            ]
            .into(),
        })
        .await
        .unwrap();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    key(&mut app, KeyCode::F(2));
    draw(&mut app, 94, 34);
    let edit = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, &topic, edit).await;
    key(&mut app, KeyCode::Tab);
    contains_text(&mut app, "prompts/demo.md");
    for _ in 0..2 {
        key(&mut app, KeyCode::Right);
        draw(&mut app, 100, 36);
    }
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Down);
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::SHIFT,
    )));
    key(&mut app, KeyCode::Delete);
    app.event(Event::Paste("改".into()));
    let preview = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, preview).await;
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    contains_text(&mut app, "改文");
    let preview = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, preview).await;
    let save = confirm(&mut app);
    apply(&mut app, &modules, &topic, save).await;
    let files = modules.read_mod("demo".to_owned()).await.unwrap();
    assert_eq!(files.files["prompts/demo.md"], "a\r\n改文\te\u{301}");
    allocator.shutdown().await;
}

#[tokio::test]
async fn preview_of_description_only_change() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let provider = |desc| {
        json!({"provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"test","models":[{"name":"chat","description":desc}]}).to_string()
    };
    modules
        .install(module::ModFiles {
            name: "demo".into(),
            revision: None,
            files: [
                (
                    "mod.json".into(),
                    json!({"name":"demo","version":"1","default_enabled":true}).to_string(),
                ),
                ("models/example.json".into(), provider("old")),
            ]
            .into(),
        })
        .await
        .unwrap();
    topic.set_mod_enabled("demo", true).await.unwrap();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 1);
    key(&mut app, KeyCode::F(2));
    draw(&mut app, 100, 36);
    let edit = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, &topic, edit).await;
    key(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'u');
    app.event(Event::Paste(provider("new")));
    let preview = ctrl(&mut app, 's');
    apply(&mut app, &modules, &topic, preview).await;
    let buf = draw(&mut app, 100, 36);
    let warning = (0..36).any(|r| line(&buf, r).contains("This topic will have no chat model"));
    let save = confirm(&mut app);
    apply(&mut app, &modules, &topic, save).await;
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 1);
    assert_eq!(app.catalog.snapshot.models[0].description, "new");
    allocator.shutdown().await;
    assert!(
        !warning,
        "preview claimed no chat model, one usable after save"
    );
}

#[tokio::test]
async fn login_unsupported_scheme() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs, Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    command(&mut app, "/login");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'u');
    app.event(Event::Paste("ftp://example.invalid/v1".into()));
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("chat".into()));
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("sample".into()));
    let action = key(&mut app, KeyCode::Enter);
    assert_eq!(action, Action::None);
    contains_text(&mut app, "Invalid API URL");
    assert!(modules.list_mods().unwrap().is_empty());
    modules.install(module::ModFiles {
        name:"demo".into(), revision:None, files:[
            ("mod.json".into(),json!({"name":"demo","version":"1","default_enabled":true}).to_string()),
            ("models/provider.json".into(),json!({"provider":"demo","adapter":"openai_completion","base_url":"ftp://example.invalid/v1","api_key":"test","models":[{"name":"chat"}]}).to_string()),
        ].into(),
    }).await.unwrap();
    modules.rescan().await.unwrap();
    topic.set_mod_enabled("demo", true).await.unwrap();
    refresh(&mut app, &topic).await;
    assert_eq!(app.catalog.usable_llms(), 0);
    let model = &app.catalog.snapshot.models[0];
    assert!(model.enabled && !model.available);
    assert_eq!(model.unavailable_reason, Some("invalid API URL"));
    let session = topic.open_session("check").await.unwrap();
    let router = session.router().await.unwrap();
    assert!(!router.route_views().iter().any(|route| route.id.is_model()));
    allocator.shutdown().await;
}
