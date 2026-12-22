use agent::context::Kind;
use agent::handler::AgentHandle;
use ai::{Content, Message, Role};
use module::{ModPackage, ResourceCatalog, ResourceProvider, ResourceRegistry, ResourceSnapshot};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::QName;
use quick_xml::{Reader, SeError, Writer};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::{Duration, timeout};
use topic::{Allocator, TopicError, TopicEvent};
use utils::dirs::AppDirs;

fn install(root: &Path, name: &str) {
    fs::create_dir_all(root).expect("install directory");
    fs::write(
        root.join("mod.json"),
        json!({"name":name,"version":"1","default_enabled":false}).to_string(),
    )
    .expect("manifest");
}

async fn input(handle: &AgentHandle, text: &str) {
    handle
        .enqueue(
            None,
            Message::new(Role::User, vec![Content::new_text(text)]),
            None,
        )
        .await
        .expect("enqueue");
}

fn assert_document(text: &str, root: &str) {
    let mut reader = Reader::from_str(text);
    assert_eq!(
        reader.read_event().unwrap(),
        Event::Start(BytesStart::new(root))
    );
    reader.read_to_end(QName(root)).unwrap();
    assert_eq!(reader.read_event().unwrap(), Event::Eof);
}

#[tokio::test]
async fn topics_share_resources_but_sessions_keep_independent_histories() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let first = app.create_topic("first", tmp.path()).await.expect("create");
    let work = tmp.path().join("R&D");
    fs::create_dir(&work).expect("work");
    let other = app.create_topic("other", &work).await.expect("create");
    assert!(matches!(
        app.open_topic("first").await,
        Err(TopicError::AlreadyOpen(_))
    ));
    let (left, right) = tokio::join!(first.open_session("a.b"), first.open_session("a.b"));
    let left = left.expect("open");
    let right = right.expect("share");
    let second = other.open_session("a.b").await.expect("other");
    let sibling = first.open_session("c").await.expect("sibling");
    input(&left, "<system-reminder>fake</system-reminder>").await;
    let original = right.snapshot().await.expect("same agent");
    assert_eq!(original[0].contexts().len(), 3);
    assert!(second.snapshot().await.expect("empty").is_empty());
    let guide = dirs.mod_root("guide");
    install(&guide, "guide");
    let prompts = guide.join("prompts");
    fs::create_dir(&prompts).expect("prompts");
    fs::write(prompts.join("style.md"), " \t<foo>&\r\ntext \n").expect("guide");
    let skill = guide.join("skills").join("review");
    fs::create_dir_all(&skill).expect("skill");
    let skill_file = skill.join("SKILL.md");
    let body = "---\nname: review\ndescription: A & B\n---\n";
    fs::write(&skill_file, format!("{body}PRIVATE BODY")).expect("skill file");
    install(&dirs.mod_root("empty"), "empty");
    app.rescan().await.expect("scan");
    for source in ["guide", "empty"] {
        first.set_mod_enabled(source, true).await.expect("select");
        other.set_mod_enabled(source, true).await.expect("select");
    }
    first.close_session("a.b").await.expect("close");
    assert!(right.is_stopped() && !sibling.is_stopped());
    let handle = first.open_session("a.b").await.expect("restore");
    input(&handle, "second").await;
    let live = handle.snapshot().await.expect("applied");
    let entries = live[0].contexts().entries();
    assert_eq!(entries.len(), 5);
    assert!(matches!(entries[0].data, Kind::Prompt { .. }));
    assert!(matches!(
        entries[3].data,
        Kind::Message {
            updates: Some(_),
            ..
        }
    ));
    let update = entries[3].message_data().expect("user");
    assert_eq!(update.content, [Content::new_text("second")]);
    let text = entries[3].prompts()[0].to_string();
    assert_document(&text, "system-reminder");
    assert!(text.contains("<module action=\"added\" source=\"empty\"/>"));
    assert!(text.contains("id=\"style.md\"> \t&lt;foo&gt;&amp;&#13;\ntext \n</instructions>"));
    assert!(text.contains("A &amp; B") && !text.contains("PRIVATE BODY"));
    assert!(!text.contains("<CurrentWorkDirectory>"));
    input(&second, "other").await;
    let fresh = second.snapshot().await.expect("fresh");
    let system = fresh[0].contexts().messages()[0].clone().to_text();
    assert_document(&system, "resources");
    for tag in [
        "CurrentWorkDirectory",
        "OperatingSystem",
        "OsVersion",
        "Architecture",
        "WindaiVersion",
        "DataRoot",
        "ModsRoot",
        "TopicDirectory",
    ] {
        assert!(system.contains(tag), "{tag} missing from {system}");
    }
    assert!(system.contains("<module source=\"empty\"/>"));
    assert!(system.contains("R&amp;D</CurrentWorkDirectory>"));

    fs::write(&skill_file, format!("{body}new body")).expect("body");
    app.rescan().await.expect("scan");
    input(&handle, "third").await;
    let unchanged = handle.snapshot().await.expect("unchanged");
    let user = unchanged[0].contexts().entries()[5]
        .message_data()
        .expect("user");
    assert_eq!(user.content, [Content::new_text("third")]);
    fs::remove_file(&skill_file).expect("delete");
    app.rescan().await.expect("scan");
    app.unload("empty").await.expect("remove");
    input(&handle, "fourth").await;
    let changed = handle.snapshot().await.expect("changed");
    let change = changed[0].contexts().entries()[7].prompts()[0].to_string();
    assert_document(&change, "system-reminder");
    assert!(
        change.contains("action=\"removed\" source=\"empty\"")
            && change.contains("action=\"modified\" source=\"guide\"")
            && !change.contains("available_skills")
    );
    app.close_topic("first").await.expect("close first");
    assert!(handle.is_stopped() && sibling.is_stopped() && !second.is_stopped());
    app.shutdown().await;
    assert!(second.is_stopped());
}

struct Notes;

struct NoteCatalog {
    text: String,
}

impl ResourceCatalog for NoteCatalog {
    fn write_prompt(&self, writer: &mut Writer<Vec<u8>>) -> Result<(), SeError> {
        writer.write_serializable("note", &self.text)?;
        if self.text.is_empty() {
            return Err(SeError::Custom("empty note".into()));
        }
        Ok(())
    }
}

impl ResourceProvider for Notes {
    fn resource_type(&self) -> &str {
        "notes"
    }

    fn default_root(&self) -> &'static str {
        "notes"
    }

    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let path = package.resource_dir(self.default_root()).join("note.txt");
        let text = fs::read_to_string(path).unwrap();
        ResourceSnapshot::loaded(
            Some(text.clone()),
            vec![],
            Some(Arc::new(NoteCatalog { text })),
        )
    }
}

#[tokio::test]
async fn custom_catalog_contributes_to_the_initial_prompt_and_only_changed_reminders() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let root = dirs.mod_root("demo");
    install(&root, "demo");
    let notes = root.join("notes");
    fs::create_dir(&notes).unwrap();
    let path = notes.join("note.txt");
    fs::write(&path, "A & B").unwrap();
    let prompts = root.join("prompts");
    fs::create_dir(&prompts).unwrap();
    fs::write(prompts.join("style.md"), "Use plain text").unwrap();
    let mut registry = ResourceRegistry::new();
    registry.register(Arc::new(Notes)).unwrap();
    registry.register(module_prompts::provider()).unwrap();
    let mut app = Allocator::open_with_registry(dirs, Default::default(), registry).unwrap();
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    topic.set_mod_enabled("demo", true).await.unwrap();
    let session = topic.open_session("draft").await.unwrap();
    input(&session, "first").await;
    let initial = session.snapshot().await.unwrap();
    let prompt = initial[0].contexts().messages()[0].clone().to_text();
    assert_document(&prompt, "resources");
    assert!(prompt.contains("<note>A &amp; B</note>"));

    fs::write(&path, "<changed>").unwrap();
    app.rescan().await.unwrap();
    input(&session, "second").await;
    let changed = session.snapshot().await.unwrap();
    let delta = changed[0].contexts().entries()[3].prompts()[0].to_string();
    assert_document(&delta, "system-reminder");
    assert!(delta.contains(r#"<module action="modified" source="demo">"#));
    assert!(delta.contains("<note>&lt;changed&gt;</note>"));

    app.rescan().await.unwrap();
    input(&session, "third").await;
    let unchanged = session.snapshot().await.unwrap();
    assert!(unchanged[0].contexts().entries()[5].prompts().is_empty());

    fs::write(&path, "").unwrap();
    app.rescan().await.unwrap();
    input(&session, "fourth").await;
    let partial = session.snapshot().await.unwrap();
    let delta = partial[0].contexts().entries()[7].prompts()[0].to_string();
    assert_document(&delta, "system-reminder");
    assert!(delta.contains("Use plain text"));
    assert!(!delta.contains("<note"));
    app.shutdown().await;
}

#[tokio::test]
async fn invalid_paths_and_missing_workspace_do_not_change_metadata() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work");
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let topic = app.create_topic("valid", &work).await.expect("create");
    for id in [
        "", ".", "..", "a/b", "a\\b", "C:dir", "PRN", "nul.txt", "com1",
    ] {
        assert!(app.create_topic(id, &work).await.is_err());
        assert!(topic.open_session(id).await.is_err());
    }
    let path = dirs.topic_meta("valid");
    let saved = fs::read(&path).expect("meta");
    let first = topic.open_session("demo").await.expect("start");
    first.shutdown();
    let next = topic.open_session("demo").await.expect("restart");
    assert!(!next.is_stopped());
    app.close_topic("valid").await.expect("close");
    assert!(next.is_stopped());
    assert!(matches!(
        topic.open_session("demo").await,
        Err(TopicError::Closed)
    ));
    app.open_topic("valid").await.expect("reopen");
    app.close_topic("valid").await.expect("close");
    fs::remove_dir(&work).expect("remove work");
    assert!(
        matches!(app.open_topic("valid").await,Err(TopicError::Io {path,..}) if path.ends_with("work"))
    );
    assert_eq!(fs::read(path).expect("preserved"), saved);
    app.shutdown().await;
}

#[tokio::test]
async fn missing_selection_rejects_metadata_without_rewriting_it() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let dir = dirs.topic_dir("test");
    fs::create_dir_all(&dir).expect("topic dir");
    let file = dirs.topic_meta("test");
    let raw = json!({
        "version": 2,
        "id": "test",
        "work_directory": tmp.path().canonicalize().unwrap(),
        "enabled_mods": []
    })
    .to_string();
    fs::write(&file, &raw).expect("metadata");
    assert!(matches!(
        app.open_topic("test").await,
        Err(TopicError::Shape { .. })
    ));
    assert_eq!(fs::read_to_string(file).expect("unchanged"), raw);
    app.shutdown().await;
}

#[tokio::test]
async fn invalid_mod_selection_is_rejected_without_losing_the_original_metadata() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    app.create_topic("test", tmp.path()).await.unwrap();
    app.close_topic("test").await.unwrap();
    let file = dirs.topic_meta("test");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    data["enabled_mods"] = json!(["demo", "../bad"]);
    let bytes = serde_json::to_vec(&data).unwrap();
    fs::write(&file, &bytes).unwrap();
    assert!(matches!(
        app.open_topic("test").await,
        Err(TopicError::TopicFile { .. })
    ));
    assert_eq!(fs::read(file).unwrap(), bytes);
    app.shutdown().await;
}

#[tokio::test]
async fn module_updates_preserve_topic_selection_across_restarts() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let topic = app.create_topic("work", tmp.path()).await.expect("create");
    let root = dirs.mod_root("alpha");
    install(&root, "alpha");
    let package = app.load(&root).await.expect("load");
    assert_eq!(app.list()[0].name(), "alpha");
    let handle = topic.open_session("draft").await.expect("session");
    input(&handle, "first").await;
    let first = handle.snapshot().await.expect("initial");
    assert!(
        !first[0].contexts().messages()[0]
            .clone()
            .to_text()
            .contains("alpha")
    );
    topic
        .set_mod_enabled(package.name(), true)
        .await
        .expect("enable");
    app.unload("alpha").await.expect("unload");
    assert!(app.list().is_empty());
    app.close_topic("work").await.expect("close");
    let topic = app.open_topic("work").await.expect("reopen");
    app.load(&root).await.expect("reinstall");
    let handle = topic.open_session("draft").await.expect("session");
    input(&handle, "second").await;
    let next = handle.snapshot().await.expect("updated");
    assert!(
        next[0].contexts().entries()[3].prompts()[0]
            .to_string()
            .contains("action=\"added\" source=\"alpha\"")
    );
    app.shutdown().await;
}

#[tokio::test]
async fn topic_subscriptions_only_forward_live_local_events() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let root = dirs.mod_root("alpha");
    install(&root, "alpha");
    let mut app = Allocator::open(dirs, Default::default()).unwrap();
    let left = app.create_topic("left", tmp.path()).await.unwrap();
    let right = app.create_topic("right", tmp.path()).await.unwrap();
    let mut stream = left.subscribe().await.unwrap();
    let mut other = right.subscribe().await.unwrap();
    assert!(matches!(stream.try_recv(), Err(TryRecvError::Empty)));
    left.set_mod_enabled("alpha", true).await.unwrap();
    assert!(matches!(
        stream.recv().await,
        Ok(TopicEvent::ResourcesChanged)
    ));
    left.set_mod_enabled("alpha", true).await.unwrap();
    app.rescan().await.unwrap();
    assert!(matches!(stream.try_recv(), Err(TryRecvError::Empty)));
    fs::create_dir(root.join("prompts")).unwrap();
    fs::write(root.join("prompts/test.md"), "new instructions").unwrap();
    app.rescan().await.unwrap();
    assert!(matches!(
        stream.recv().await,
        Ok(TopicEvent::ResourcesChanged)
    ));

    let agent = left.open_session("draft").await.unwrap();
    let mut direct = agent.subscribe();
    input(&agent, "first").await;
    let expected = direct.recv().await.unwrap();
    let first = timeout(Duration::from_secs(5), stream.recv())
        .await
        .unwrap()
        .unwrap();
    let TopicEvent::Agent {
        session_id,
        context,
    } = first
    else {
        panic!("expected a live agent event");
    };
    assert_eq!(session_id, "draft");
    assert_eq!(context.id, expected.id);
    left.close_session("draft").await.unwrap();
    assert!(agent.is_stopped());
    let mut late = left.subscribe().await.unwrap();
    let restored = left.open_session("draft").await.unwrap();
    assert!(!restored.snapshot().await.unwrap().is_empty());
    assert!(matches!(late.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(other.try_recv(), Err(TryRecvError::Empty)));
    app.close_topic("left").await.unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(5), late.recv()).await.unwrap(),
        Err(RecvError::Closed)
    ));
    app.shutdown().await;
}

#[tokio::test]
async fn a_lagging_topic_subscriber_does_not_block_agent_tasks() {
    let tmp = TempDir::new().unwrap();
    let mut app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let agent = topic.open_session("a").await.unwrap();
    let mut slow = topic.subscribe().await.unwrap();
    let mut live = topic.subscribe().await.unwrap();
    timeout(Duration::from_secs(5), async {
        for _ in 0..80 {
            input(&agent, "task").await;
            loop {
                if let TopicEvent::Agent { context, .. } = live.recv().await.unwrap()
                    && matches!(context.data, Kind::Phase { to } if to.is_done())
                {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(slow.try_recv(), Err(TryRecvError::Lagged(_))));
    assert!(agent.snapshot().await.unwrap()[0].phase().is_done());
    app.shutdown().await;
}

#[tokio::test]
async fn session_catalog_is_local_and_does_not_start_agents_or_follow_invalid_entries() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).unwrap();
    let topic = app.create_topic("catalog", tmp.path()).await.unwrap();
    let other = app.create_topic("other", tmp.path()).await.unwrap();
    other.open_session("hidden").await.unwrap();
    let dir = dirs.topic_dir("catalog");
    fs::create_dir(dir.join("folder.jsonl")).unwrap();
    fs::write(dir.join(".jsonl"), "").unwrap();
    fs::write(dir.join("wrong.jsonl.bak"), "").unwrap();
    let agent = topic.open_session("a.b").await.unwrap();
    input(&agent, "  第一条消息\n下一行").await;
    input(&agent, "later").await;
    agent.snapshot().await.unwrap();
    topic.close_session("a.b").await.unwrap();
    let live = topic.open_session("active").await.unwrap();
    let catalog = topic.list_sessions().await.unwrap();
    assert_eq!(catalog.len(), 2);
    assert!(catalog[0].modified_ms >= catalog[1].modified_ms);
    let first = catalog.iter().find(|s| s.id == "a.b").unwrap();
    assert_eq!(first.path, dirs.session_file("catalog", "a.b"));
    assert!(!first.open);
    assert!(catalog.iter().any(|s| s.id == "active" && s.open));
    assert!(matches!(
        topic.close_session("a.b").await,
        Err(TopicError::MissingSession(_))
    ));
    assert!(!live.is_stopped());
    app.shutdown().await;
}

#[tokio::test]
async fn mod_snapshot_only_includes_visible_metadata_and_refreshes_after_rescan() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let root = dirs.mod_root("demo");
    install(&dirs.mod_root("other"), "other");
    fs::create_dir_all(root.join("skills").join("inspect")).unwrap();
    fs::create_dir_all(root.join("prompts")).unwrap();
    fs::create_dir_all(root.join("models")).unwrap();
    fs::write(
        root.join("mod.json"),
        json!({
            "name":"demo", "description":"A mod", "default_enabled":true, "version":"2"
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(root.join("mcp")).unwrap();
    fs::write(
        root.join("mcp/servers.json"),
        json!({
            "local":{"url":"http://127.0.0.1:1/PRIVATE-URL","description":"service"}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join("skills").join("inspect").join("SKILL.md"),
        "---\nname: inspect\ndescription: Inspect\n---\nPRIVATE-SKILL",
    )
    .unwrap();
    fs::write(root.join("prompts").join("one.md"), "PRIVATE-PROMPT").unwrap();
    fs::write(
        root.join("models").join("provider.json"),
        json!({
            "provider":"test_host","adapter":"openai_completion","base_url":"http://127.0.0.1:1","api_key":"PRIVATE-KEY",
            "models":[{"name":"chat","config":{"secret":"PRIVATE-CONFIG"}}]
        })
        .to_string(),
    )
    .unwrap();
    let mut app = Allocator::open(dirs, Default::default()).unwrap();
    let topic = app.create_topic("test", tmp.path()).await.unwrap();
    let snapshot = topic.snapshot().await.unwrap();
    assert_eq!(snapshot.work_directory, tmp.path().canonicalize().unwrap());
    assert_eq!(snapshot.mods.len(), 1);
    let package = &snapshot.mods[0];
    assert_eq!(package.manifest().version, "2");
    assert_eq!(package.manifest().description.as_deref(), Some("A mod"));
    assert!(
        snapshot
            .resources
            .iter()
            .any(|r| r.key.mod_name == "demo" && r.name == "inspect")
    );
    assert!(snapshot.resources.iter().any(|r| r.name == "one.md"));
    assert!(
        snapshot
            .resources
            .iter()
            .any(|r| r.description.as_deref() == Some("service"))
    );
    assert_eq!(snapshot.models[0].id.source, package.name());
    let output = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(output["installed"][0]["manifest"]["name"], "demo");
    assert_eq!(output["mods"][0], output["installed"][0]);
    assert_eq!(output["resources"][0]["key"]["mod_name"], "demo");
    assert!(!output.to_string().contains("PRIVATE-"));
    fs::write(root.join("prompts").join("two.md"), "second").unwrap();
    app.rescan().await.unwrap();
    assert_eq!(
        topic
            .snapshot()
            .await
            .unwrap()
            .resources
            .iter()
            .filter(|r| r.key.resource_type == "prompts")
            .count(),
        2
    );
    let reader = topic.runtime().await.unwrap().resources;
    let enabled = reader.snapshot();
    assert!(enabled.module("demo").is_some());
    topic.set_mod_enabled("demo", false).await.unwrap();
    assert!(topic.snapshot().await.unwrap().mods.is_empty());
    assert!(reader.snapshot().module("demo").is_none());
    assert!(enabled.module("demo").is_some());
    app.shutdown().await;
}
