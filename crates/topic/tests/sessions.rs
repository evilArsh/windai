use agent::context::{Context, Kind};
use agent::handler::AgentHandle;
use agent::log::Log;
use ai::{Content, Message, Role};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use topic::{Allocator, HistorySource, TopicError};
use utils::dirs::AppDirs;

fn install(root: &Path, name: &str) {
    fs::create_dir_all(root).expect("install directory");
    fs::write(
        root.join("mod.json"),
        json!({"name":name,"version":1}).to_string(),
    )
    .expect("manifest");
}

async fn input(handle: &AgentHandle, text: &str) {
    handle
        .enqueue(
            None,
            Message::new(Role::User, vec![Content::new_text(text)]),
        )
        .await
        .expect("enqueue");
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
    let path = dirs.session_file("first", "a.b");
    let before = first.session_snapshot("a.b").await.expect("preview");
    assert_eq!(before.source, HistorySource::Recovered);
    assert!(!path.exists());
    let cwd = format!("<cwd>{}</cwd>", first.state().work_directory().display());
    let other_prompt = other
        .session_snapshot("a.b")
        .await
        .expect("preview")
        .initial_prompt
        .expect("system")
        .message()
        .to_text();
    assert!(other_prompt.contains("R&amp;D</cwd>"));
    assert!(!other_prompt.contains(&cwd));
    assert!(
        before
            .initial_prompt
            .expect("empty full")
            .message()
            .to_text()
            .contains(&cwd)
    );
    let (left, right) = tokio::join!(first.open_session("a.b"), first.open_session("a.b"));
    let left = left.expect("open");
    let right = right.expect("share");
    let second = other.open_session("a.b").await.expect("other");
    let sibling = first.open_session("c").await.expect("sibling");
    assert_eq!(first.list_sessions().await.expect("list"), ["a.b", "c"]);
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
    app.rescan().expect("scan");
    for source in ["guide", "empty"] {
        first.enable_mod(source).await.expect("select");
        other.enable_mod(source).await.expect("select");
    }
    let preview = first.session_snapshot("a.b").await.expect("live");
    assert_eq!(preview.source, HistorySource::Memory);
    let update = preview.nodes[&1].preview.clone().expect("delta").message();
    let text = update.clone().to_text();
    assert!(text.contains("<module action=\"added\" source=\"empty\"/>"));
    assert!(text.contains("id=\"style.md\"> \t&lt;foo&gt;&amp;&#13;\ntext \n</instructions>"));
    assert!(text.contains("A &amp; B") && !text.contains("PRIVATE BODY"));
    assert!(!text.contains("<cwd>"));
    let saved = fs::read(&path).expect("log");
    first.close_session("a.b").await.expect("close");
    assert!(right.is_stopped() && !sibling.is_stopped());
    let replay = first.session_snapshot("a.b").await.expect("replay");
    assert_eq!(replay.source, HistorySource::Recovered);
    assert_eq!(preview.nodes[&1].preview, replay.nodes[&1].preview);
    assert!(
        replay.nodes[&1].contexts.messages()[0]
            .clone()
            .to_text()
            .contains(&cwd)
    );
    assert_eq!(fs::read(&path).expect("unchanged"), saved);
    let handle = first.open_session("a.b").await.expect("restore");
    input(&handle, "second").await;
    input(&second, "other").await;
    let live = first.session_snapshot("a.b").await.expect("applied");
    let entries = live.nodes[&1].contexts.entries();
    assert_eq!(entries.len(), 5);
    assert!(matches!(entries[0].data, Kind::Prompt { .. }));
    assert_eq!(
        entries[3].message_data().expect("user").content,
        [update.content[0].clone(), Content::new_text("second")]
    );
    assert!(matches!(
        entries[3].data,
        Kind::Message {
            updates: Some(_),
            ..
        }
    ));
    assert!(live.nodes[&1].preview.is_none());
    assert_eq!(original[0].contexts().len(), 3);
    let fresh = second.snapshot().await.expect("fresh");
    assert!(
        fresh[0].contexts().messages()[0]
            .clone()
            .to_text()
            .contains("<module source=\"empty\"/>")
    );
    assert_eq!(
        Log::read(&path)
            .iter()
            .filter(|entry| entry.has_prompt_sync())
            .count(),
        2
    );
    fs::write(&skill_file, format!("{body}new body")).expect("body");
    app.rescan().expect("scan");
    assert!(
        first.session_snapshot("a.b").await.expect("preview").nodes[&1]
            .preview
            .is_none()
    );
    fs::remove_file(&skill_file).expect("delete");
    app.rescan().expect("scan");
    app.unload("empty").expect("remove");
    let change = first.session_snapshot("a.b").await.expect("change").nodes[&1]
        .preview
        .clone()
        .expect("delta")
        .message()
        .to_text();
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
        assert!(topic.session_snapshot(id).await.is_err());
    }
    let path = dirs.topic_meta("valid");
    let saved = fs::read(&path).expect("meta");
    let first = topic.open_session("demo").await.expect("start");
    first.shutdown();
    let next = topic.open_session("demo").await.expect("restart");
    assert!(!next.is_stopped());
    topic.shutdown();
    let reopened = app.open_topic("valid").await.expect("reopen");
    assert!(next.is_stopped());
    assert_eq!(
        reopened.state().work_directory(),
        work.canonicalize().expect("absolute")
    );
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
    let raw = json!({"version":1,"id":"test","work_directory":tmp.path()}).to_string();
    fs::write(&file, &raw).expect("metadata");
    assert!(app.open_topic("test").await.is_err());
    assert_eq!(fs::read_to_string(file).expect("unchanged"), raw);
    app.shutdown().await;
}

#[tokio::test]
async fn recovery_uses_only_surviving_deltas_and_the_actual_fork_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let topic = app.create_topic("test", tmp.path()).await.expect("topic");
    let handle = topic.open_session("draft").await.expect("session");
    input(&handle, "first").await;
    let first = handle.snapshot().await.expect("first history");
    install(&dirs.mod_root("alpha"), "alpha");
    app.rescan().expect("alpha");
    topic.enable_mod("alpha").await.expect("enable");
    input(&handle, "second").await;
    let second = handle.snapshot().await.expect("second history");
    install(&dirs.mod_root("beta"), "beta");
    app.rescan().expect("beta");
    topic.enable_mod("beta").await.expect("enable");
    input(&handle, "third").await;
    let third = handle.snapshot().await.expect("third history");
    topic.close_session("draft").await.expect("close");
    let path = dirs.session_file("test", "partial");
    let mut log = Log::open(&path);
    log.append(&Context::spawn(1, None, None)).expect("root");
    let initial = first[0].contexts().entries();
    log.append(&initial[0]).expect("full");
    log.append(&initial[1]).expect("user");
    log.append(&Context::spawn(2, Some(1), None))
        .expect("child");
    log.append(&Context::fork(2, 1, &initial[1].id))
        .expect("inherit system");
    let missing = &second[0].contexts().entries()[3];
    log.append(&Context::spawn(3, Some(1), None))
        .expect("child");
    log.append(&Context::fork(3, 1, &missing.id))
        .expect("missing anchor");
    log.append(&third[0].contexts().entries()[5])
        .expect("only beta survives");
    drop(log);
    let view = topic.session_snapshot("partial").await.expect("replay");
    let preview = |node| {
        view.nodes[&node]
            .preview
            .as_ref()
            .expect("preview")
            .message()
    };
    let root = preview(1).to_text();
    assert!(root.contains("source=\"alpha\"") && !root.contains("source=\"beta\""));
    assert_eq!(preview(2).role, Role::User);
    assert_eq!(preview(3).role, Role::System);
    app.shutdown().await;
}

#[tokio::test]
async fn topic_selection_is_frozen_at_creation_and_stored_even_when_empty() {
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let first = app.create_topic("first", tmp.path()).await.expect("create");
    let meta = fs::read(dirs.topic_meta("first")).expect("read");
    let meta: serde_json::Value = serde_json::from_slice(&meta).expect("json");
    assert_eq!(meta["enabled_mods"], json!([]));
    install(&dirs.mod_root("alpha"), "alpha");
    app.rescan().expect("rescan");
    let view = first.session_snapshot("a").await.expect("preview");
    let prompt = view.initial_prompt.expect("full").message().to_text();
    assert!(!prompt.contains("alpha"));
    assert!(!prompt.contains("资源术语"));
    app.shutdown().await;
}
