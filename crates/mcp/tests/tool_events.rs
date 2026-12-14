use mcp::{BUILTIN_SOURCE, McpEvent, ServiceState, init};
use rmcp::model::{
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, SubscriptionFilter,
    Tool,
};
use rmcp::service::{RequestContext, RoleServer, SubscriptionContext};
use rmcp::{ErrorData, ServerHandler};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};
use tokio::time::timeout;

#[derive(Default)]
struct DynamicTools {
    enabled: AtomicBool,
    trigger: Arc<Notify>,
}

impl ServerHandler for DynamicTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(requested.supported_by(&self.get_info().capabilities))
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        self.trigger.notified().await;
        self.enabled.store(true, Ordering::SeqCst);
        context
            .sink()
            .notify_tool_list_changed()
            .await
            .expect("tools subscription");
        Ok(())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = if self.enabled.load(Ordering::SeqCst) {
            vec![Tool::new("echo", "echo", Arc::new(Default::default()))]
        } else {
            vec![]
        };
        Ok(ListToolsResult::with_all_items(tools))
    }
}

async fn next(rx: &mut broadcast::Receiver<McpEvent>) -> McpEvent {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("event before deadline")
        .expect("open")
}

#[tokio::test]
async fn an_empty_service_can_publish_new_tools_without_a_call_or_restart() {
    let registry = init(Default::default());
    let mut rx = registry.subscribe();
    let mut second = registry.subscribe();
    let service = DynamicTools::default();
    let trigger = service.trigger.clone();
    registry
        .acquire_builtin(service)
        .await
        .expect("start builtin");
    let start = next(&mut rx).await;
    assert_eq!(next(&mut second).await, start);
    drop(second);
    assert_eq!(start.source, BUILTIN_SOURCE);
    assert_eq!(start.state, ServiceState::Starting);
    assert_eq!(
        next(&mut rx).await.state,
        ServiceState::Ready { tools: vec![] }
    );
    trigger.notify_one();
    let update = next(&mut rx).await;
    assert_eq!(update.server, start.server);
    assert!(
        serde_json::to_value(&update)
            .expect("wire")
            .get("generation")
            .is_none()
    );
    assert_eq!(
        update.state,
        ServiceState::ToolsChanged {
            tools: vec!["echo".into()]
        }
    );
    assert_eq!(registry.list_tools()[0].tool.name, "echo");
    registry.shutdown().await;
    for state in [
        ServiceState::Stopping,
        ServiceState::Stopped,
        ServiceState::Removed,
    ] {
        assert_eq!(next(&mut rx).await.state, state);
    }
}
