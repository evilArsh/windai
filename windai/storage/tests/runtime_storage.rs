use tempfile::TempDir;
use wind_storage::Storage;
use wind_wire::{AgentMode, AgentRole, Block, Body, Content, PendingKind, Role};

async fn database() -> (TempDir, Storage, i64) {
    let dir = TempDir::new().unwrap();
    let storage = Storage::open(&dir.path().join("test.db")).await.unwrap();
    let topic = storage
        .create_topic(None, "runtime", None, None, None)
        .await
        .unwrap();
    (dir, storage, topic)
}

async fn child(storage: &Storage, topic: i64, parent: i64, mode: AgentMode, phase: &str) -> i64 {
    storage
        .create_node(
            topic,
            Some(parent),
            AgentRole::Child,
            mode == AgentMode::Background,
            phase,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn create_node_and_edge_round_trip() {
    let (_dir, s, topic) = database().await;
    let root = s
        .create_node(topic, None, AgentRole::Main, false, "running")
        .await
        .unwrap();
    let child = s
        .create_node(topic, Some(root), AgentRole::Child, true, "running")
        .await
        .unwrap();
    s.create_edge(root, "call", child).await.unwrap();
    let call = s.spawn_call_of_child(child).await.unwrap().unwrap();
    assert_eq!(call.parent_id, root);
    assert_eq!(call.call_id, "call");
    assert_eq!(call.child_id, child);
}

#[tokio::test]
async fn main_is_unique_and_topic_reads_are_isolated_and_ordered() {
    let (_dir, s, topic) = database().await;
    let main = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    assert_eq!(main, s.ensure_main(topic, AgentMode::Sync).await.unwrap());
    let other = s
        .create_topic(None, "other", None, None, None)
        .await
        .unwrap();
    let other_main = s.ensure_main(other, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, main, AgentMode::Sync, "running").await;
    let first = s
        .create_pending(
            sub,
            PendingKind::User,
            vec![Content::new_text("first".into())],
            None,
        )
        .await
        .unwrap();
    let second = s
        .create_pending(main, PendingKind::User, vec![], None)
        .await
        .unwrap();
    s.create_pending(other_main, PendingKind::User, vec![], None)
        .await
        .unwrap();
    assert_eq!(
        s.list_instances_by_topic(topic)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [main, sub]
    );
    assert_eq!(
        s.list_pending_by_topic(topic)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [first, second]
    );
}

#[tokio::test]
async fn closing_pending_only_deletes_the_target_subtree() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, root, AgentMode::Sync, "running").await;
    let grandchild = child(&s, topic, sub, AgentMode::Sync, "running").await;
    for id in [root, sub, grandchild] {
        s.create_pending(id, PendingKind::User, vec![], None)
            .await
            .unwrap();
    }
    s.close_pending(sub).await.unwrap();
    let rows = s.list_pending_by_topic(topic).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].instance_id, root);
    s.close_pending(-1).await.unwrap();
    assert_eq!(s.list_pending_by_topic(topic).await.unwrap().len(), 1);
}

#[tokio::test]
async fn result_delivery_claim_happens_once() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let child = child(&s, topic, root, AgentMode::Background, "done").await;
    s.create_edge(root, "call", child).await.unwrap();
    let call = s.spawn_call_of_child(child).await.unwrap().unwrap();
    assert_eq!(call.parent_id, root);
    assert_eq!(call.call_id, "call");
    assert_eq!(call.child_id, child);
    assert!(call.result_delivered_at.is_none());
    assert_eq!(s.claim_result_delivery(child).await.unwrap(), Some(child));
    assert_eq!(s.claim_result_delivery(child).await.unwrap(), None);
    assert!(
        s.spawn_call_of_child(child)
            .await
            .unwrap()
            .unwrap()
            .result_delivered_at
            .is_some()
    );
    assert!(s.spawn_call_of_child(-1).await.unwrap().is_none());
}

#[tokio::test]
async fn background_input_is_atomic_idempotent_and_checks_parent_phase() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, root, AgentMode::Background, "done").await;
    s.create_edge(root, "call", sub).await.unwrap();
    let tx = s.begin().await.unwrap();
    let db = tx.storage();
    db.claim_result_delivery(sub).await.unwrap();
    db.insert_background_result(root, vec![], sub)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        s.spawn_call_of_child(sub)
            .await
            .unwrap()
            .unwrap()
            .result_delivered_at
            .is_none()
    );
    assert!(s.list_pending_by_topic(topic).await.unwrap().is_empty());
    for phase in [
        "running",
        "waiting_children",
        "suspended",
        "done",
        "failed",
        "cancelled",
        "aborted",
    ] {
        s.update_instance_phase(root, phase).await.unwrap();
        let inserted = s
            .insert_background_result(root, vec![Content::new_text("reply".into())], sub)
            .await
            .unwrap();
        assert_eq!(
            inserted.is_some(),
            matches!(phase, "running" | "waiting_children" | "suspended" | "done"),
            "{phase}"
        );
        assert!(
            s.insert_background_result(root, vec![], sub)
                .await
                .unwrap()
                .is_none()
        );
        s.close_pending(root).await.unwrap();
    }
    assert!(
        s.insert_background_result(-1, vec![], sub)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn llm_outcome_is_recorded_per_instance() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    s.record_llm_outcome(root, Some(42), None).await.unwrap();
    let row = s.get_llm_outcome(root).await.unwrap().unwrap();
    assert_eq!(row.message_id, Some(42));
    assert_eq!(row.error, None);
    s.record_llm_outcome(root, None, Some("boom"))
        .await
        .unwrap();
    let row = s.get_llm_outcome(root).await.unwrap().unwrap();
    assert_eq!(row.message_id, None);
    assert_eq!(row.error.as_deref(), Some("boom"));
}

#[tokio::test]
async fn child_reply_comes_from_the_recorded_outcome() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, root, AgentMode::Background, "done").await;
    let turn = s.create_turn(topic, sub, None).await.unwrap();
    let message = s.create_message(turn, Role::Assistant, None).await.unwrap();
    let blocks = [Block {
        role: Role::Assistant,
        seq: 0,
        revision: 0,
        body: Body::Text {
            content: "reply".into(),
        },
    }];
    s.create_blocks(message, &blocks).await.unwrap();
    s.record_llm_outcome(sub, Some(message), None)
        .await
        .unwrap();
    s.create_edge(root, "call", sub).await.unwrap();
    let rows = s.list_child_states(root, &["call"]).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reply_part.as_deref(), Some("reply"));
}

#[tokio::test]
async fn child_without_an_outcome_has_no_reply() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, root, AgentMode::Background, "done").await;
    s.create_edge(root, "call", sub).await.unwrap();
    let rows = s.list_child_states(root, &["call"]).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reply_part, None);
}

#[tokio::test]
async fn child_reply_reads_every_text_block() {
    let (_dir, s, topic) = database().await;
    let root = s.ensure_main(topic, AgentMode::Sync).await.unwrap();
    let sub = child(&s, topic, root, AgentMode::Background, "done").await;
    let turn = s.create_turn(topic, sub, None).await.unwrap();
    let message = s.create_message(turn, Role::Assistant, None).await.unwrap();
    let blocks = [
        Block {
            role: Role::Assistant,
            seq: 0,
            revision: 0,
            body: Body::Text {
                content: "first".into(),
            },
        },
        Block {
            role: Role::Assistant,
            seq: 1,
            revision: 0,
            body: Body::Reasoning {
                item_id: None,
                content: "thought".into(),
            },
        },
        Block {
            role: Role::Assistant,
            seq: 2,
            revision: 0,
            body: Body::Text {
                content: "second".into(),
            },
        },
    ];
    s.create_blocks(message, &blocks).await.unwrap();
    s.record_llm_outcome(sub, Some(message), None)
        .await
        .unwrap();
    s.create_edge(root, "call", sub).await.unwrap();
    let rows = s.list_child_states(root, &["call"]).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].reply_part.as_deref(), Some("first"));
    assert_eq!(rows[1].reply_part.as_deref(), Some("second"));
}
