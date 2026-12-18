//! 覆盖一次识别往返的地址、认证头、表单与响应映射

use ai::{Adapter, AdapterType, Content, Message, Model, ProviderError, Role, adapter_of, once};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const RESULT: &str = "\n\n\n{\"id\":\"ocr-1\",\"object\":\"ocr.result\",\"created\":1735689600,\"purpose\":\"rich_layout_recognition\",\"page_count\":2,\"pages\":[{\"index\":0,\"text\":\"first\",\"finish_reason\":\"stop\"},{\"index\":1,\"text\":\"second\",\"finish_reason\":\"stop\"}],\"usage\":{\"input_tokens\":120,\"output_tokens\":30,\"total_tokens\":150}}";

const ERROR: &str = "{\"error\":{\"message\":\"OCR did not finish in time\",\"type\":\"timeout\",\"param\":null,\"code\":\"ocr_timeout\"}}";

fn adapter() -> Arc<dyn Adapter> {
    adapter_of(AdapterType::DeepSeekOcr)
}

/// 识别一次：按一条用户消息构造报文，再发一次非流式请求
async fn recognize(
    adapter: &Arc<dyn Adapter>,
    model: &Model,
    content: Vec<Content>,
) -> Result<Message, ProviderError> {
    let contexts = [Message::new(Role::User, content)];
    let body = adapter.body(model, &contexts, None).await?;
    once(adapter.as_ref(), model, body).await
}

/// 待识别的文件，写在临时目录里
fn scan(dir: &Path) -> Content {
    let path = dir.join("scan.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    Content::new_file_source(path.to_str().unwrap())
}

/// 把用例里的服务地址、端点与密钥安到模型描述上
fn model(server: &Server, endpoint: Option<&str>, api_key: &str) -> Model {
    Model {
        endpoint: endpoint.map(str::to_string),
        ..Model::new(
            "provider",
            "deepseek",
            "ocr",
            "ocr",
            AdapterType::DeepSeekOcr,
            server.base_url(),
            api_key,
        )
    }
}

#[tokio::test]
async fn the_form_carries_the_purpose_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(200, RESULT).await;
    let adapter = adapter();
    let request = scan(dir.path());

    let message = recognize(&adapter, &model(&server, None, "sk-test"), vec![request])
        .await
        .expect("identify the file");

    let seen = server.seen();
    assert_eq!(
        seen[0].path, "/v1/tools/ocr",
        "the address is the base plus the path supplied by the adapter"
    );
    assert_eq!(
        seen[0].authorization.as_deref(),
        Some("Bearer sk-test"),
        "the credential is injected by the host into the auth header"
    );
    assert!(
        seen[0]
            .content_type
            .as_deref()
            .is_some_and(|value| value.starts_with("multipart/form-data")),
        "the body is a form, not a json document"
    );
    let body = String::from_utf8_lossy(&seen[0].body);
    assert!(
        body.contains("name=\"purpose\"") && body.contains("text_recognition"),
        "the default purpose only asks for text"
    );
    assert!(
        body.contains("filename=\"scan.png\""),
        "the file keeps its name so the provider can report on it"
    );
    assert!(
        seen[0]
            .body
            .windows(8)
            .any(|window| window == b"\x89PNG\r\n\x1a\n"),
        "the raw bytes of the file ride along"
    );
    assert_eq!(message.role, ai::Role::User);
    let pages: Vec<serde_json::Value> = message
        .content
        .iter()
        .map(|content| match content {
            Content::Text { content } => serde_json::from_str(content).expect("a page"),
            other => panic!("expected a text block, got {other:?}"),
        })
        .collect();
    assert_eq!(pages.len(), 2, "one text block per page");
    assert_eq!(pages[1]["text"], "second");
}

#[tokio::test]
async fn a_configured_purpose_switches_the_recognition_to_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(200, RESULT).await;
    let model = Model {
        config: Some(serde_json::Map::from_iter([(
            "purpose".to_string(),
            serde_json::json!("rich_layout_recognition"),
        )])),
        ..model(&server, None, "")
    };

    recognize(&adapter(), &model, vec![scan(dir.path())])
        .await
        .expect("identify the file");

    let body = String::from_utf8_lossy(&server.seen()[0].body).into_owned();
    assert!(body.contains("rich_layout_recognition"));
}

#[tokio::test]
async fn a_word_document_keeps_its_name_and_the_default_purpose() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.docx");
    std::fs::write(&path, b"PK\x03\x04").unwrap();
    let server = Server::start(200, RESULT).await;

    let _ = recognize(
        &adapter(),
        &model(&server, None, ""),
        vec![Content::new_file_source(path.to_str().unwrap())],
    )
    .await
    .expect("identify the file");

    let body = String::from_utf8_lossy(&server.seen()[0].body).into_owned();
    assert!(body.contains("text_recognition"));
    assert!(body.contains("filename=\"report.docx\""));
}

#[tokio::test]
async fn a_network_file_is_downloaded_and_uploaded_with_its_name_and_purpose() {
    let download = Server::start(200, "PK-network-file").await;
    let ocr = Server::start(200, RESULT).await;
    recognize(
        &adapter(),
        &model(&ocr, None, "sk-test"),
        vec![
            Content::new_text("read the document"),
            Content::new_file_source(format!("{}/report.docx?token=test", download.base_url())),
            Content::new_file_source("unused.pdf"),
        ],
    )
    .await
    .unwrap();
    let downloaded = download.seen();
    assert_eq!(downloaded[0].path, "/report.docx?token=test");
    assert_eq!(downloaded[0].authorization, None);
    let uploaded = ocr.seen();
    let body = String::from_utf8_lossy(&uploaded[0].body);
    assert!(body.contains("filename=\"report.docx\""));
    assert!(body.contains("text_recognition"));
    assert!(body.contains("PK-network-file"));
}

#[tokio::test]
async fn a_custom_endpoint_overrides_the_adapters_path() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(200, RESULT).await;
    let adapter = adapter();
    let request = scan(dir.path());

    let _ = recognize(
        &adapter,
        &model(&server, Some("/v1/ocr"), ""),
        vec![request],
    )
    .await
    .expect("identify the file");
    assert_eq!(server.seen()[0].path, "/v1/ocr");
}

#[tokio::test]
async fn an_error_object_in_a_200_is_refused_rather_than_read_as_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(200, ERROR).await;
    let adapter = adapter();
    let request = scan(dir.path());

    let error = recognize(&adapter, &model(&server, None, ""), vec![request])
        .await
        .expect_err("refuse the error body");
    assert!(
        matches!(error, ProviderError::Adapter(_)),
        "a failure reported inside a 200 is an adapter level refusal"
    );
    assert!(error.to_string().contains("OCR did not finish in time"));
}

#[tokio::test]
async fn a_rejected_upload_surfaces_the_status_and_the_body() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(413, "the file exceeds the limit").await;
    let adapter = adapter();
    let request = scan(dir.path());

    let error = recognize(&adapter, &model(&server, None, ""), vec![request])
        .await
        .expect_err("surface the status");
    match error {
        ProviderError::Status { code, body } => {
            assert_eq!(code, 413);
            assert!(body.contains("the file exceeds the limit"));
        }
        other => panic!("expected a status error, got {other}"),
    }
}

/// 一次请求的路径、认证头、内容类型与完整的表单
#[derive(Clone)]
struct Seen {
    path: String,
    authorization: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

/// 本地假服务
///
/// 只服务本文件的用例。响应不分块、不使用 keep-alive，写完就关闭连接
struct Server {
    seen: Arc<Mutex<Vec<Seen>>>,
    base_url: String,
}

impl Server {
    /// 服务的基地址
    fn base_url(&self) -> String {
        self.base_url.clone()
    }

    /// 收到过的请求
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("lock the mutex").clone()
    }

    async fn start(status: u16, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
        let base_url = format!(
            "http://{}",
            listener.local_addr().expect("read the local address")
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                if let Some(request) = read_request(&mut socket).await {
                    recorded.lock().expect("lock the mutex").push(request);
                }
                let _ = respond(&mut socket, status, body).await;
            }
        });
        Self { seen, base_url }
    }
}

/// 读一次请求，返回头部字段与完整的请求体
async fn read_request(socket: &mut TcpStream) -> Option<Seen> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = head_end(&buffer) {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            if buffer.len() >= end + body_len(&head) {
                let mut lines = head.lines();
                let request_line = lines.next()?;
                let path = request_line.split_whitespace().nth(1)?.to_string();
                let authorization = header(&head, "authorization");
                let content_type = header(&head, "content-type");
                return Some(Seen {
                    path,
                    authorization,
                    content_type,
                    body: buffer[end..].to_vec(),
                });
            }
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// 头部某个字段的值
fn header(head: &str, name: &str) -> Option<String> {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_string())
}

/// 头部结束的位置，即空行之后的偏移
fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// 头部里声明的请求体长度
fn body_len(head: &str) -> usize {
    header(head, "content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// 把固定的一段 body 写回去
async fn respond(socket: &mut TcpStream, status: u16, body: &str) -> io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Error" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(body.as_bytes()).await?;
    socket.flush().await?;
    socket.shutdown().await
}
