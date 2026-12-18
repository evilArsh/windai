use super::schema::deepseek_ocr::{
    DsFinishReason, DsOcrDocument, DsOcrErrorBody, DsOcrPage, DsOcrPurpose, DsOcrResult,
    DsOcrResultPage,
};
use crate::adapter::{Adapter, AdapterType, Body, FrameFn, ResponseFn};
use crate::error::AdapterError;
use crate::message::{Content, Message, Meta, Role, Usage};
use crate::model::Model;
use crate::tool::Tools;
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use utils::file::FileBytes;

pub struct DeepSeekOcr;

#[async_trait]
impl Adapter for DeepSeekOcr {
    fn kind(&self) -> AdapterType {
        AdapterType::DeepSeekOcr
    }

    fn default_endpoint(&self) -> &'static str {
        "/v1/tools/ocr"
    }

    async fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        _tools: Option<&[Tools]>,
    ) -> Result<Body, AdapterError> {
        let message = contexts
            .last()
            .ok_or_else(|| AdapterError::Unsupported("ocr requires a message".to_owned()))?;
        let file = local_of(&message.content).await?;
        Ok(Body::Multipart(
            Form::new()
                .part("file", Part::bytes(file.bytes).file_name(file.name))
                .text("purpose", purpose_of(model).to_string()),
        ))
    }

    fn response(&self) -> ResponseFn {
        response_of
    }

    fn frame(&self) -> Option<FrameFn> {
        None
    }
}

fn response_of(data: &[u8]) -> Result<Message, AdapterError> {
    message_of(document_of(data)?)
}

fn document_of(data: &[u8]) -> Result<DsOcrDocument, AdapterError> {
    let value: Value = serde_json::from_slice(data)?;
    if value.get("error").is_some() {
        let DsOcrErrorBody { error } = serde_json::from_value(value)?;
        return Err(AdapterError::Refused {
            message: error.message,
            code: error.code,
        });
    }
    let result: DsOcrResult = serde_json::from_value(value)?;
    Ok(DsOcrDocument {
        id: result.id,
        created: result.created,
        purpose: result.purpose,
        pages: result.pages.into_iter().map(page_of).collect(),
        usage: Usage {
            input_tokens: result.usage.input_tokens,
            output_tokens: result.usage.output_tokens,
            cached_input_tokens: None,
            cache_write_tokens: None,
        },
    })
}

fn message_of(document: DsOcrDocument) -> Result<Message, AdapterError> {
    let mut content = Vec::with_capacity(document.pages.len());
    for page in &document.pages {
        if page.truncated {
            log::warn!("ocr page {} stopped at the output limit", page.index);
        }
        content.push(Content::new_text(serde_json::to_string(page)?));
    }
    let meta = Meta {
        created_at: Some(document.created),
        usage: Some(document.usage),
    };
    Ok(Message {
        role: Role::User,
        content,
        meta,
    })
}

fn page_of(page: DsOcrResultPage) -> DsOcrPage {
    DsOcrPage {
        index: page.index,
        text: page.text,
        truncated: matches!(page.finish_reason, DsFinishReason::Length),
    }
}

async fn local_of(content: &[Content]) -> Result<FileBytes, AdapterError> {
    let Some(Content::File {
        source: Some(source),
        ..
    }) = content
        .iter()
        .find(|content| matches!(content, Content::File { .. }))
    else {
        return Err(AdapterError::Unsupported(
            "ocr requires the file to have a local path or HTTP(S) source".to_owned(),
        ));
    };
    if source
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || source
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        Ok(FileBytes::read_network(source).await?)
    } else {
        Ok(FileBytes::read_sync(source)?)
    }
}

/// config 的 `purpose` 改选逐页布局识别，缺省只取文字
fn purpose_of(model: &Model) -> DsOcrPurpose {
    model
        .config
        .as_ref()
        .and_then(|config| config.get("purpose"))
        .and_then(Value::as_str)
        .and_then(|purpose| purpose.parse().ok())
        .unwrap_or(DsOcrPurpose::TextRecognition)
}

#[cfg(test)]
mod tests {
    use super::{DeepSeekOcr, local_of, purpose_of, response_of};
    use crate::adapter::{Adapter, AdapterType};
    use crate::error::AdapterError;
    use crate::message::{Content, Role};
    use crate::model::Model;
    use crate::vendors::schema::deepseek_ocr::{DsOcrPage, DsOcrPurpose};

    const RESULT: &str = "\n\n\n{\"id\":\"ocr-1\",\"object\":\"ocr.result\",\"created\":1735689600,\"purpose\":\"text_recognition\",\"page_count\":2,\"pages\":[{\"index\":0,\"text\":\"first\",\"finish_reason\":\"stop\"},{\"index\":1,\"text\":\"second\",\"finish_reason\":\"length\"}],\"usage\":{\"input_tokens\":120,\"output_tokens\":30,\"total_tokens\":150}}";

    #[test]
    fn the_path_is_the_endpoint_the_document_publishes() {
        assert_eq!(DeepSeekOcr.default_endpoint(), "/v1/tools/ocr");
    }

    fn parsed(data: &[u8]) -> Vec<DsOcrPage> {
        response_of(data)
            .expect("parse")
            .content
            .into_iter()
            .map(|content| match content {
                Content::Text { content } => serde_json::from_str(&content).expect("a page"),
                other => panic!("expected a text block, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn every_page_rides_along_as_its_own_text_block() {
        let message = response_of(RESULT.as_bytes()).expect("parse");
        assert_eq!(message.role, Role::User);
        assert_eq!(message.content.len(), 2);
        assert_eq!(message.meta.created_at, Some(1_735_689_600));
        assert_eq!(
            message.meta.usage.map(|usage| usage.input_tokens),
            Some(120)
        );
    }

    #[test]
    fn keepalive_newlines_before_the_body_are_ignored() {
        let pages = parsed(RESULT.as_bytes());
        assert_eq!(pages[0].text, "first");
        assert_eq!(pages[1].index, 1);
    }

    #[test]
    fn a_page_that_stopped_at_the_limit_is_marked_truncated() {
        let pages = parsed(RESULT.as_bytes());
        assert!(!pages[0].truncated);
        assert!(pages[1].truncated);
    }

    #[test]
    fn an_error_body_is_refused_with_its_message() {
        let error = response_of(
            br#"{"error":{"message":"OCR did not finish in time","type":"timeout","param":null,"code":"ocr_timeout"}}"#,
        )
        .expect_err("refuse the error body");
        assert!(matches!(error, AdapterError::Refused { code: Some(_), .. }));
        assert!(error.to_string().contains("OCR did not finish in time"));
    }

    fn config_of(purpose: &str) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([("purpose".to_string(), serde_json::json!(purpose))])
    }

    #[test]
    fn the_purpose_follows_the_config_and_defaults_to_text() {
        let model = Model::new(
            "provider",
            "deepseek",
            "ocr",
            "",
            AdapterType::DeepSeekOcr,
            "http://localhost",
            "",
        );
        assert_eq!(purpose_of(&model), DsOcrPurpose::TextRecognition);

        let configured = Model {
            config: Some(config_of("rich_layout_recognition")),
            ..model.clone()
        };
        assert_eq!(purpose_of(&configured), DsOcrPurpose::RichLayoutRecognition);

        let unknown = Model {
            config: Some(config_of("nope")),
            ..model
        };
        assert_eq!(purpose_of(&unknown), DsOcrPurpose::TextRecognition);
    }

    #[tokio::test]
    async fn content_without_a_source_is_refused() {
        let error = local_of(&[Content::new_file("JVBERg==", None)])
            .await
            .expect_err("refuse the content");

        assert!(matches!(error, AdapterError::Unsupported(_)));
    }

    #[tokio::test]
    async fn only_the_first_file_is_read_and_other_content_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        let file = local_of(&[
            Content::new_text("read this"),
            Content::new_image("https://example.com/ignored.png"),
            Content::new_file_source(path.to_str().unwrap()),
            Content::new_file_source(dir.path().join("missing.pdf").to_str().unwrap()),
        ])
        .await
        .unwrap();
        assert_eq!(file.name, "first.pdf");
        assert_eq!(file.bytes, b"%PDF");
    }

    #[tokio::test]
    async fn a_first_file_without_source_is_not_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("second.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        let error = local_of(&[
            Content::new_file("JVBERg==", None),
            Content::new_file_source(path.to_str().unwrap()),
        ])
        .await
        .unwrap_err();
        assert!(matches!(error, AdapterError::Unsupported(_)));
        assert!(matches!(
            local_of(&[Content::new_text("no files")]).await,
            Err(AdapterError::Unsupported(_))
        ));
    }
}
