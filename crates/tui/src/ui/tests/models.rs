use super::*;
use crate::ui::InputContext;

fn model(source: &str, provider: &str, name: &str, enabled: bool) -> ModelInfo {
    ModelInfo {
        id: ModelId {
            source: source.into(),
            name: name.into(),
        },
        provider: provider.into(),
        description: String::new(),
        adapter: AdapterType::OpenAICompletion,
        context_window: None,
        enabled,
        available: true,
        unavailable_reason: None,
    }
}

fn catalog(second: bool) -> Catalog {
    let mut catalog = Catalog::default();
    catalog.snapshot.models = vec![
        model("mod_a", "deepseek", "chat", true),
        model("mod_a", "deepseek", "small", false),
        model("mod_b", "openai", "chat", second),
    ];
    catalog
}

#[test]
fn model_drawer_groups_choices_above_the_prompt_without_changing_the_draft() {
    let mut app = App::default();
    app.update(Update::Resources(catalog(false), Refresh::Sync));
    app.event(Event::Paste("draft".into()));
    let frame = draw(&mut app, 86, 22);
    let link = app.screen.models;
    assert_eq!(line(&frame, link.y).trim(), "[▴ Models] medium");
    assert!(app.screen.usage.is_empty());
    mouse(&mut app, DOWN, link.x + 2, link.y);
    let frame = draw(&mut app, 86, 22);
    let popup = app.popup.as_ref().unwrap();
    assert_eq!(popup.area.bottom(), link.y);
    assert!(line(&frame, link.y).contains("[▾ Models]"));
    let body = popup.body;
    for (row, expected) in body
        .rows()
        .zip(["DeepSeek", "✓ chat", "○ small", "OpenAI", "○ chat"])
    {
        assert!(line(&frame, row.y).contains(expected));
    }
    assert_eq!(mouse(&mut app, DOWN, body.x, body.y), Action::None);
    let second = Resource::Model(model("mod_b", "openai", "chat", false).id);
    assert_eq!(
        mouse(&mut app, DOWN, body.x + 2, body.y + 4),
        Action::Request(Request::SetEnabled(second.clone(), true))
    );
    app.update(Update::Resources(
        catalog(true),
        Refresh::Selection(second.clone()),
    ));
    let frame = draw(&mut app, 86, 22);
    assert!(line(&frame, body.y + 4).contains("✓ chat"));
    assert_eq!(
        key(&mut app, KeyCode::Char(' ')),
        Action::Request(Request::SetEnabled(second.clone(), false))
    );
    app.update(Update::Resources(
        catalog(false),
        Refresh::Selection(second),
    ));
    draw(&mut app, 86, 22);
    key(&mut app, KeyCode::Up);
    assert_eq!(app.popup.as_ref().unwrap().list.selected, 2);
    key(&mut app, KeyCode::Down);
    assert_eq!(app.popup.as_ref().unwrap().list.selected, 4);
    key(&mut app, KeyCode::Home);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert!(app.management.is_some());
    key(&mut app, KeyCode::Esc);
    assert!(app.management.is_none());
    mouse(&mut app, DOWN, link.x, link.y);
    assert!(app.popup.is_none());
    assert_eq!(app.editor.value, "draft");
}

#[test]
fn model_drawer_scrolls_across_groups_and_works_in_short_terminals() {
    let mut app = App::default();
    command(&mut app, "/models");
    let frame = draw(&mut app, 42, 16);
    assert!((0..frame.area.height).any(|y| line(&frame, y).contains("No models")));
    key(&mut app, KeyCode::Esc);
    app.catalog.snapshot.models = (0..25)
        .map(|i| model(&format!("mod{i:02}"), &format!("host{i:02}"), "chat", true))
        .collect();
    key(&mut app, KeyCode::F(8));
    draw(&mut app, 40, 15);
    key(&mut app, KeyCode::End);
    let frame = draw(&mut app, 40, 15);
    let body = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, body.bottom() - 2).contains("host24"));
    let expected = Action::Request(Request::SetEnabled(
        Resource::Model(model("mod24", "host24", "chat", true).id),
        false,
    ));
    assert_eq!(
        mouse(&mut app, DOWN, body.x + 2, body.bottom() - 1),
        expected
    );
    mouse(&mut app, MouseEventKind::ScrollUp, body.x, body.y);
    draw(&mut app, 40, 15);
    let popup = app.popup.as_ref().unwrap();
    assert!(!popup.heading(popup.list.selected));
    key(&mut app, KeyCode::Home);
    let frame = draw(&mut app, 20, 6);
    let body = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, body.y).contains("host00"));
    assert!(line(&frame, body.y + 1).contains("✓ chat"));
    key(&mut app, KeyCode::F(8));
    assert!(app.popup.is_none());
}

#[test]
fn drawer_matches_provider_ids_across_mods_and_tracks_the_selected_model_on_reload() {
    let mut app = App::default();
    let mut catalog = Catalog::default();
    catalog.snapshot.models = vec![
        model("quickstart", "huawei_maas", "chat", true),
        model("quickstart", "deepseek", "other", true),
        model("custom", "huawei_maas", "chat", false),
        model("openai", "", "unspecified", true),
    ];
    app.update(Update::Resources(catalog, Refresh::Sync));
    key(&mut app, KeyCode::F(8));
    let frame = draw(&mut app, 86, 24);
    let body = app.popup.as_ref().unwrap().body;
    let heading = |label: &str| {
        body.rows()
            .find(|r| line(&frame, r.y).contains(label))
            .unwrap()
            .y
    };
    assert!(line(&frame, heading("DeepSeek") + 1).contains("✓ other"));
    assert!(line(&frame, heading("Unspecified") + 1).contains("✓ unspecified"));
    let group = heading("Huawei MaaS");
    for (y, name, source) in [
        (group + 1, "✓ chat", "quickstart"),
        (group + 2, "○ chat", "custom"),
    ] {
        let row = line(&frame, y);
        assert!(row.contains(name) && row.contains(source), "{row}");
    }
    let target = Resource::Model(model("custom", "huawei_maas", "chat", false).id);
    assert_eq!(
        mouse(&mut app, DOWN, body.x + 2, group + 2),
        Action::Request(Request::SetEnabled(target.clone(), true))
    );

    let mut refreshed = Catalog::default();
    refreshed.snapshot.models = vec![
        model("custom", "openai", "chat", true),
        model("quickstart", "huawei_maas", "chat", true),
    ];
    app.update(Update::Resources(
        refreshed,
        Refresh::Selection(target.clone()),
    ));
    let frame = draw(&mut app, 86, 24);
    let body = app.popup.as_ref().unwrap().body;
    let row = body
        .rows()
        .find(|r| line(&frame, r.y).contains("OpenAI"))
        .unwrap()
        .y
        + 1;
    assert!(line(&frame, row).contains("custom"));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::SetEnabled(target, false))
    );
}

#[test]
fn management_reload_keeps_model_id() {
    let mut app = App::default();
    app.update(Update::Resources(catalog(false), Refresh::Sync));
    key(&mut app, KeyCode::F(2));
    key(&mut app, KeyCode::Tab);
    draw(&mut app, 86, 24);
    key(&mut app, KeyCode::End);
    draw(&mut app, 86, 24);
    let target = app.popup.as_ref().unwrap().action(&app.catalog).unwrap();
    let mut next = catalog(false);
    next.snapshot
        .models
        .insert(0, model("aaa", "openai", "chat", false));
    app.update(Update::Resources(next, Refresh::Sync));
    draw(&mut app, 86, 24);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::Request(target));
}

#[test]
fn last_model_confirmation_with_two_queued_changes() {
    let mut app = App::default();
    app.update(Update::Resources(catalog(true), Refresh::Sync));
    assert_eq!(app.catalog.usable_llms(), 2);
    key(&mut app, KeyCode::F(8));
    draw(&mut app, 86, 24);
    let first = Resource::Model(model("mod_a", "deepseek", "chat", true).id);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::SetEnabled(first.clone(), false))
    );
    key(&mut app, KeyCode::End);
    draw(&mut app, 86, 24);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    let mut updated = catalog(true);
    updated.snapshot.models[0].enabled = false;
    app.update(Update::Resources(updated, Refresh::Selection(first)));
    draw(&mut app, 86, 24);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.input_context(), InputContext::Confirmation);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert!(app.management.is_none());
    assert_eq!(app.input_context(), InputContext::Other);
}
