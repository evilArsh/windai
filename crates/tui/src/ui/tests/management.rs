use super::*;
use crate::backend::EditReply;
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;
use topic::{Allocator, Modules, TopicHandle};
use utils::dirs::AppDirs;

async fn apply(app: &mut App, modules: &Modules, topic: &TopicHandle, action: Action) {
    let Action::Request(Request::Edit(edit)) = action else {
        panic!("expected edit, got {action:?}")
    };
    let result = edit.run(modules.clone(), topic).await;
    if let Err(error) = &result {
        panic!("edit failed: {error}");
    }
    app.update(Update::Edited(result.map_err(|error| error.to_string())));
}

async fn refresh(app: &mut App, topic: &TopicHandle) {
    let snapshot = topic.snapshot().await.unwrap();
    let installed = snapshot.installed.iter().map(|m| m.name.clone()).collect();
    app.update(Update::Resources(
        Catalog {
            installed,
            snapshot,
        },
        Refresh::Sync,
    ));
    draw(app, 100, 36);
}

fn confirm(app: &mut App) -> Action {
    assert_eq!(key(app, KeyCode::Enter), Action::None);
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
            "adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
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
    topic.enable_mod("demo").await.unwrap();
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
async fn init_installs_one_enabled_model_without_leaking_or_overwriting_credentials() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut allocator = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let modules = allocator.modules();
    let mut app = App::default();
    refresh(&mut app, &topic).await;
    assert_eq!(command(&mut app, "/init"), Action::None);
    contains_text(&mut app, "OpenAI");
    contains_text(&mut app, "openai_responses");
    contains_text(&mut app, "openai_completion");
    contains_text(&mut app, "deepseek_ocr");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Enter);
    contains_text(&mut app, "https://api.openai.com/v1");
    ctrl(&mut app, 'u');
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Invalid API URL");
    let base_url = "https://proxy.example.invalid/v1";
    app.event(Event::Paste(format!(" {base_url}\r\n")));
    key(&mut app, KeyCode::Tab);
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
    assert_eq!(value["base_url"], base_url);
    assert_eq!(value["adapter"], "openai_completion");
    assert_eq!(value["models"][0]["name"], "custom-model");
    assert!(value["models"][0].get("context_window").is_none());
    assert_eq!(value["models"][0]["config"]["stream"], true);
    assert_eq!(value["models"][0]["rule"][0]["path"], "reason");
    assert!(!dir.join("prompts").exists() && !dir.join("skills").exists());
    command(&mut app, "/init");
    assert!(app.management.is_none());
    assert_eq!(
        app.notice.as_ref().unwrap().text,
        "Quickstart already installed"
    );
    assert_eq!(fs::read(&provider).unwrap(), bytes);
    let next = allocator.create_topic("next", tmp.path()).await.unwrap();
    assert_eq!(next.snapshot().await.unwrap().models.len(), 1);
    allocator.shutdown().await;
}

#[test]
fn narrow_init_stacks_all_adapters_and_supports_direct_selection() {
    let mut app = App::default();
    command(&mut app, "/init");
    let frame = draw(&mut app, 48, 14);
    let row = |name: &str| (0..14).find(|&y| line(&frame, y).contains(name)).unwrap();
    assert!(row("openai_completion") < row("openai_responses"));
    let ocr = row("deepseek_ocr");
    assert!(row("openai_responses") < ocr && ocr < row("API URL"));
    assert!(row("API URL") < row("API key"));
    let x = (0..48).find(|&x| frame[(x, ocr)].symbol() == "d").unwrap();
    assert_ne!(frame[(x, ocr)].bg, MINT);
    mouse(&mut app, DOWN, x, ocr);
    assert_eq!(draw(&mut app, 48, 14)[(x, ocr)].bg, MINT);
}

#[test]
fn setup_keeps_adapter_names_distinct_at_minimum_width() {
    let mut app = App::default();
    command(&mut app, "/init");
    let frame = draw(&mut app, 20, 14);
    let text = (0..14).map(|y| line(&frame, y)).collect::<String>();
    for label in [
        "Provider",
        "OpenAI",
        "Adapter",
        "openai_completion",
        "openai_responses",
        "deepseek_ocr",
        "API URL",
        "https://api.open",
        "Model",
        "gpt-5.4-mini",
        "API key",
    ] {
        assert!(text.contains(label), "missing {label} in {text}");
    }
    key(&mut app, KeyCode::Tab);
    let frame = draw(&mut app, 20, 6);
    assert!(line(&frame, 1).contains("Adapter"));
    assert!(line(&frame, 2).contains("openai_completion"));
    assert!(line(&frame, 3).contains("openai_responses"));
    assert!(line(&frame, 4).contains("deepseek_ocr"));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    app.event(Event::Paste("private-key".into()));
    let frame = draw(&mut app, 20, 6);
    let text = (0..6).map(|y| line(&frame, y)).collect::<String>();
    assert!(text.contains("API key") && text.contains("••••"));
    assert!(!text.contains("private-key"));
}

#[test]
fn changing_provider_resets_the_secret_and_url_and_shows_every_adapter() {
    let mut app = App::default();
    command(&mut app, "/init");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    app.event(Event::Paste("/custom".into()));
    contains_text(&mut app, "https://api.openai.com/v1/custom");
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    app.event(Event::Paste("private-key".into()));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Right);
    contains_text(&mut app, "DeepSeek");
    contains_text(&mut app, "https://api.deepseek.com");
    contains_text(&mut app, "openai_completion");
    contains_text(&mut app, "openai_responses");
    contains_text(&mut app, "deepseek_ocr");
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "Invalid API key");
    key(&mut app, KeyCode::Esc);
    assert!(app.management.is_none());
    assert!(app.editor.value.is_empty());
}

#[test]
fn init_reports_partial_failure_without_offering_to_install_again() {
    let mut app = App::default();
    command(&mut app, "/init");
    app.update(Update::Edited(Ok(EditReply::EnableFailed(
        "offline".into(),
    ))));
    assert!(app.management.is_none());
    let notice = app.notice.as_ref().unwrap();
    assert_eq!(notice.color, RED);
    assert_eq!(notice.text, "Installed. Activation failed · offline");
}
