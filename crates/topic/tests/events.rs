use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::{fs, time::Duration};
use tempfile::TempDir;
use tokio::time::timeout;
use topic::{Allocator, Subscription};
use utils::dirs::AppDirs;

async fn next(stream: &mut Subscription) -> Value {
    let entry = timeout(Duration::from_secs(4), stream.recv())
        .await
        .expect("event before deadline")
        .expect("connected");
    serde_json::to_value(entry).expect("wire data")
}

fn module(dirs: &AppDirs, key: &str) {
    let root = dirs.mod_root("demo");
    fs::create_dir_all(root.join("models")).expect("dir");
    fs::write(
        root.join("mod.json"),
        r#"{"name":"demo","version":1,"default_enabled":true}"#,
    )
    .expect("manifest");
    fs::write(root.join("models/test.json"),json!({"adapter":"openai_completion","base_url":"https://private.invalid","api_key":key,"models":[{"name":"chat"}]}).to_string()).expect("provider");
}

#[tokio::test]
async fn topic_events_are_scoped_and_key_rotation_is_visible_without_a_request() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    module(&dirs, "private-key");
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("open");
    let a = app.create_topic("a", tmp.path()).await.expect("a");
    let b = app
        .create_topic_with_mods("b", tmp.path(), Default::default())
        .await
        .expect("b");
    let mut left = a.subscribe().await.expect("subscribe");
    let mut right = b.subscribe().await.expect("subscribe");
    let first = next(&mut left).await;
    assert_eq!(first["seq"], 0);
    assert_eq!(first["event"]["kind"], "snapshot");
    assert_eq!(
        first["event"]["state"]["topics"]["a"]["resources"]["enabled_mods"],
        json!(["demo"])
    );
    assert_eq!(
        next(&mut right).await["event"]["state"]["topics"]["b"]["resources"]["models"],
        json!([])
    );
    assert!(
        first["event"]["state"]["topics"]["a"]["resources"]["models"][0]
            .get("revision")
            .is_none()
    );
    assert!(!first.to_string().contains("private-key"));
    assert!(!first.to_string().contains("private.invalid"));
    module(&dirs, "rotated-secret");
    app.rescan().expect("rescan");
    let update = next(&mut left).await;
    assert_eq!(update["seq"], 1);
    assert_eq!(update["event"]["event"]["kind"], "resources_changed");
    assert_eq!(
        update["event"]["event"]["changes"]["models"]["modified"][0]["name"],
        "chat"
    );
    assert!(!update.to_string().contains("rotated-secret"));
    app.rescan().expect("no op");
    b.enable_mod("demo").await.expect("enable");
    assert_eq!(
        next(&mut right).await["event"]["event"]["changes"]["models"]["added"][0]["name"],
        "chat"
    );
    a.disable_mod("demo").await.expect("disable");
    assert_eq!(
        next(&mut left).await["event"]["event"]["changes"]["models"]["removed"][0]["name"],
        "chat"
    );
    app.close_topic("a").await.expect("close");
    let a = app.open_topic("a").await.expect("reopen");
    let snapshot = next(&mut a.subscribe().await.expect("again")).await;
    assert_eq!(
        snapshot["event"]["state"]["topics"]["a"]["resources"]["enabled_mods"],
        json!([])
    );
    app.shutdown().await;
}

#[tokio::test]
async fn a_late_subscription_includes_faults_and_does_not_create_read_only_sessions() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("open");
    let topic = app.create_topic("draft", tmp.path()).await.expect("create");
    let mut events = topic.subscribe_session("view").await.expect("page");
    let initial = next(&mut events).await;
    assert!(!dirs.session_file("draft", "view").exists());
    assert_eq!(
        initial["event"]["state"]["topics"]["draft"]["sessions"]["view"]["records"],
        json!([])
    );
    let handle = topic.open_session("view").await.expect("agent");
    handle
        .enqueue(
            None,
            Message::new(Role::User, vec![Content::new_text("start")]),
        )
        .await
        .expect("input");
    assert!(
        handle.snapshot().await.expect("barrier")[0]
            .phase()
            .is_done()
    );
    let live = next(&mut topic.subscribe_session("view").await.expect("subscribe")).await;
    let session = &live["event"]["state"]["topics"]["draft"]["sessions"]["view"];
    assert_eq!(session["source"], "memory");
    assert!(session.get("incomplete").is_none());
    let records = session["records"].as_array().expect("records");
    assert!(records.iter().any(|r| r["kind"] == "fault"));
    assert_eq!(records[0]["kind"], "spawn");
    topic.close_session("view").await.expect("stop");
    let replay = next(&mut topic.subscribe_session("view").await.expect("again")).await;
    let restored = &replay["event"]["state"]["topics"]["draft"]["sessions"]["view"];
    assert_eq!(restored["source"], "recovered");
    assert_eq!(session["records"], restored["records"]);
    app.shutdown().await;
}

#[tokio::test]
async fn new_topics_use_only_manifest_defaults_and_reopening_preserves_user_choices() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let write = |name: &str, flag: Option<bool>| {
        let root = dirs.mod_root(name);
        fs::create_dir_all(&root).expect("dir");
        let mut manifest = json!({"name":name,"version":1});
        if let Some(value) = flag {
            manifest["default_enabled"] = json!(value);
        }
        fs::write(root.join("mod.json"), manifest.to_string()).expect("manifest");
    };
    write("plain", None);
    write("manual", Some(false));
    write("basic", Some(true));
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("open");
    assert_eq!(app.list().len(), 3);
    let a = app.create_topic("a", tmp.path()).await.expect("create");
    let mut events = a.subscribe().await.expect("topic");
    let initial = next(&mut events).await;
    let resources = &initial["event"]["state"]["topics"]["a"]["resources"];
    assert_eq!(resources["enabled_mods"], json!(["basic"]));
    assert_eq!(resources["mods"][0]["default_enabled"], true);
    a.enable_mod("manual").await.expect("manual");
    a.disable_mod("basic").await.expect("disable");
    app.close_topic("a").await.expect("close");
    write("plain", Some(true));
    app.rescan().expect("rescan");
    let a = app.open_topic("a").await.expect("reopen");
    let b = app.create_topic("b", tmp.path()).await.expect("new");
    for (topic, id, enabled) in [
        (a, "a", json!(["manual"])),
        (b, "b", json!(["basic", "plain"])),
    ] {
        let state = next(&mut topic.subscribe().await.expect("topic")).await;
        assert_eq!(
            state["event"]["state"]["topics"][id]["resources"]["enabled_mods"],
            enabled
        );
    }
    app.shutdown().await;
}

#[tokio::test]
async fn global_removal_preserves_intent_but_local_disable_survives_reinstall() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    module(&dirs, "test-key");
    let mut app = Allocator::open(dirs, Default::default()).expect("open");
    let a = app.create_topic("a", tmp.path()).await.expect("a");
    let b = app.create_topic("b", tmp.path()).await.expect("b");
    let mut stream = a.subscribe().await.expect("events");
    next(&mut stream).await;
    app.unload("demo").expect("remove");
    let removed = next(&mut stream).await;
    assert_eq!(
        removed["event"]["event"]["changes"]["missing_mods"],
        json!(["demo"])
    );
    b.disable_mod("demo").await.expect("disable while missing");
    app.rescan().expect("restore");
    assert_eq!(
        next(&mut stream).await["event"]["event"]["changes"]["effective_mods"],
        json!(["demo"])
    );
    let mut page = b.subscribe().await.expect("empty");
    assert_eq!(
        next(&mut page).await["event"]["state"]["topics"]["b"]["resources"]["models"],
        json!([])
    );
    app.shutdown().await;
}

#[tokio::test]
async fn a_slow_subscriber_can_reconnect_without_losing_complete_history() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs, Default::default()).expect("open");
    let topic = app.create_topic("draft", tmp.path()).await.expect("topic");
    let handle = topic.open_session("a").await.expect("session");
    let mut slow = topic.subscribe_session("a").await.expect("events");
    let first = next(&mut slow).await;
    for i in 0..80 {
        handle
            .enqueue(
                None,
                Message::new(Role::User, vec![Content::new_text(i.to_string())]),
            )
            .await
            .expect("enqueue");
    }
    let nodes = handle.snapshot().await.expect("all applied");
    assert_eq!(nodes[0].contexts().messages().len(), 161);
    timeout(Duration::from_secs(2), async {
        while slow.recv().await.is_some() {}
    })
    .await
    .expect("overflow closes stream");
    let mut fresh = topic.subscribe_session("a").await.expect("reconnect");
    let reset = next(&mut fresh).await;
    assert_ne!(reset["stream_id"], first["stream_id"]);
    assert_eq!(reset["seq"], 0);
    let records = reset["event"]["state"]["topics"]["draft"]["sessions"]["a"]["records"]
        .as_array()
        .expect("records");
    assert_eq!(
        records
            .iter()
            .filter(|entry| entry["kind"] == "fault")
            .count(),
        80
    );
    app.shutdown().await;
}

#[tokio::test]
async fn metadata_write_failure_keeps_selection() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    module(&dirs, "");
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("open");
    let topic = app.create_topic("draft", tmp.path()).await.expect("create");
    let dir = dirs.topic_dir("draft");
    fs::rename(dirs.topic_meta("draft"), dir.join("saved")).expect("move");
    fs::create_dir(dirs.topic_meta("draft")).expect("block");
    assert!(topic.disable_mod("demo").await.is_err());
    let state = next(&mut topic.subscribe().await.expect("topic state")).await;
    assert_eq!(
        state["event"]["state"]["topics"]["draft"]["resources"]["enabled_mods"],
        json!(["demo"])
    );
    app.shutdown().await;
}

#[tokio::test]
async fn a_retained_registry_does_not_hold_the_application_stream_open_after_shutdown() {
    let tmp = TempDir::new().expect("temp");
    let app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).expect("open");
    let registry = app.registry().clone();
    let mut stream = app.subscribe();
    next(&mut stream).await;
    app.shutdown().await;
    assert!(
        timeout(Duration::from_secs(1), stream.recv())
            .await
            .expect("stream ended")
            .is_none()
    );
    assert!(registry.list_tools().is_empty());
}
