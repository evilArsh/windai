use agent::router::CatalogQuery;
use guide::AppRegistry;
use module::ResourceRegistry;
use tempfile::TempDir;

use utils::dirs::AppDirs;

#[tokio::test]
async fn guide_management_tools_are_topic_scoped_and_shared_by_sessions() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let resources = ResourceRegistry::new();
    let registry = AppRegistry::builtin(resources).unwrap();
    let (mut allocator, guides) = registry.open(dirs, Default::default()).unwrap();
    assert!(!guides.index().contains_key("models"));
    assert!(guides.read("models").is_err());

    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let first = topic.open_session("first").await.unwrap();
    let second = topic.open_session("second").await.unwrap();
    let query = CatalogQuery {
        host_source: Some("guide".into()),
        ..Default::default()
    };
    for session in [first, second] {
        let catalog = session.router().await.unwrap().catalog(&query);
        assert!(catalog.tools.iter().any(|tool| tool.id.tool_name == "read"));
        assert!(
            catalog
                .tools
                .iter()
                .any(|tool| tool.id.tool_name == "install")
        );
        assert!(
            !catalog
                .tools
                .iter()
                .any(|tool| tool.id.tool_name == "write_rule")
        );
        assert!(
            !catalog
                .hosts
                .iter()
                .any(|name| name == "mcp" || name == "skills")
        );
    }
    allocator.shutdown().await;
}

#[tokio::test]
async fn plain_topic_keeps_the_direct_api_without_installing_guide_hosts() {
    let tmp = TempDir::new().unwrap();
    let mut allocator =
        topic::Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let session = topic.open_session("test").await.unwrap();
    assert!(
        session
            .router()
            .await
            .unwrap()
            .catalog(&Default::default())
            .hosts
            .is_empty()
    );
    assert_eq!(
        topic.runtime().await.unwrap().environment().topic_id,
        "work"
    );
    allocator.shutdown().await;
}
