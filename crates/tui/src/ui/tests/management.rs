use super::*;
use std::fs;
use tempfile::TempDir;
use topic::{Allocator, Modules, TopicHandle};
use utils::dirs::AppDirs;

async fn apply(app: &mut App, modules: &Modules, action: Action) {
    let Action::Request(Request::Edit(edit)) = action else {
        panic!("expected edit, got {action:?}")
    };
    let result = edit.run(modules.clone()).await;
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
        None,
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
    let action = key(&mut app, KeyCode::Enter);
    apply(&mut app, &modules, action).await;
    let action = key(&mut app, KeyCode::F(1));
    apply(&mut app, &modules, action).await;
    contains_text(&mut app, "Mod 格式");
    assert_eq!(confirm(&mut app), Action::None);
    key(&mut app, KeyCode::Esc);
    contains_text(&mut app, "mod.json");
    ctrl(&mut app, 'n');
    app.event(Event::Paste("prompts/demo.md".into()));
    key(&mut app, KeyCode::Enter);
    app.event(Event::Paste("First revision".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, action).await;
    contains_text(&mut app, "校验通过");
    let dir = dirs.mod_root("demo");
    assert!(!dir.exists());
    let action = confirm(&mut app);
    apply(&mut app, &modules, action).await;
    assert!(app.management.is_none());
    let file = dir.join("prompts/demo.md");
    assert_eq!(fs::read_to_string(&file).unwrap(), "First revision");
    refresh(&mut app, &topic).await;

    let action = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, action).await;
    for _ in 0..2 {
        key(&mut app, KeyCode::Tab);
    }
    contains_text(&mut app, "prompts/demo.md");
    ctrl(&mut app, 'a');
    app.event(Event::Paste("Second revision".into()));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, action).await;
    key(&mut app, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&file).unwrap(), "First revision");
    contains_text(&mut app, "Second revision");
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, action).await;
    let action = confirm(&mut app);
    apply(&mut app, &modules, action).await;
    assert_eq!(fs::read_to_string(&file).unwrap(), "Second revision");
    topic.enable_mod("demo").await.unwrap();
    refresh(&mut app, &topic).await;
    key(&mut app, KeyCode::Tab);
    contains_text(&mut app, "demo/chat");
    let action = key(&mut app, KeyCode::Char('e'));
    apply(&mut app, &modules, action).await;
    let action = key(&mut app, KeyCode::F(1));
    apply(&mut app, &modules, action).await;
    contains_text(&mut app, "规则语法");
    key(&mut app, KeyCode::Esc);
    contains_text(&mut app, "规则 JSON");
    ctrl(&mut app, 'a');
    app.event(Event::Paste("[".into()));
    assert_eq!(ctrl(&mut app, 's'), Action::None);
    contains_text(&mut app, "规则格式错误");
    ctrl(&mut app, 'a');
    app.event(Event::Paste(
        r#"[{"kind":"set","path":"temperature","value":0.6}]"#.into(),
    ));
    let action = ctrl(&mut app, 's');
    apply(&mut app, &modules, action).await;
    contains_text(&mut app, "改写后");
    contains_text(&mut app, "temperature");
    let provider = dir.join("models/example.json");
    assert!(
        !fs::read_to_string(&provider)
            .unwrap()
            .contains("temperature")
    );
    let action = confirm(&mut app);
    apply(&mut app, &modules, action).await;
    assert!(
        fs::read_to_string(provider)
            .unwrap()
            .contains("temperature")
    );
    allocator.shutdown().await;
}

#[test]
fn management_waits_for_a_reply_and_preserves_an_invalid_name() {
    let mut app = App::default();
    key(&mut app, KeyCode::F(2));
    key(&mut app, KeyCode::Char('n'));
    app.event(Event::Paste("demo".into()));
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Edit(_))
    ));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    app.update(Update::Edited(Err("invalid name".to_owned())));
    contains_text(&mut app, "invalid name");
    contains_text(&mut app, "demo");
    key(&mut app, KeyCode::Esc);
    assert!(app.management.is_none());
}
