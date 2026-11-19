use super::schema::deepseek_ocr::{
    DsFinishReason, DsOcrDocument, DsOcrErrorBody, DsOcrPage, DsOcrPurpose, DsOcrResult,
    DsOcrResultPage,
};
use crate::adapter::OcrAdapter;
use crate::error::{AdapterError, ProviderError};
use crate::file::FileBytes;
use crate::message::{Content, Message, Meta, Role, Usage};
use crate::{Model, client};
use reqwest::header;
use reqwest::multipart::{Form, Part};
use serde_json::Value;

/// 无图 Word、PowerPoint 能直接提取文字的后缀
const DIRECT_TEXT: [&str; 4] = ["doc", "docx", "ppt", "pptx"];

pub struct DeepSeekOcr;

#[async_trait::async_trait]
impl OcrAdapter for DeepSeekOcr {
    fn endpoint(&self) -> &'static str {
        "/v1/tools/ocr"
    }

    async fn send(&self, model: &Model, content: &Content) -> Result<Message, ProviderError> {
        let path = model.endpoint.as_deref().unwrap_or_else(|| self.endpoint());
        let url = client::endpoint_url(&model.base_url, path)?;
        let file = local_of(content)?;
        let response = client::post(&url, &model.api_key)?
            .header(header::ACCEPT, "application/json")
            .multipart(self.build_request(file))
            .send()
            .await
            .map_err(|error| ProviderError::Transport(error.to_string()))?;
        let response = client::ensure_success(response).await?;
        let bytes = response
            .bytes()
            .await
            .map_err(|error| ProviderError::Transport(error.to_string()))?;
        Ok(self.parse_response(&bytes)?)
    }
}

impl DeepSeekOcr {
    fn build_request(&self, file: FileBytes) -> Form {
        let purpose = purpose_of(&file.name);
        Form::new()
            .part("file", Part::bytes(file.bytes).file_name(file.name))
            .text("purpose", purpose.to_string())
    }

    fn parse_response(&self, data: &[u8]) -> Result<Message, AdapterError> {
        message_of(document_of(data)?)
    }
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

fn local_of(content: &Content) -> Result<FileBytes, AdapterError> {
    let Content::File {
        source: Some(source),
        ..
    } = content
    else {
        return Err(AdapterError::Unsupported(
            "ocr reads a file from a local source".to_owned(),
        ));
    };
    FileBytes::read_sync(source).map_err(AdapterError::from)
}

/// 无图 Word、PowerPoint 直接提取文字，其余文件逐页识别
fn purpose_of(name: &str) -> DsOcrPurpose {
    let suffix = std::path::Path::new(name)
        .extension()
        .and_then(|suffix| suffix.to_str())
        .map(str::to_lowercase);
    match suffix.as_deref() {
        Some(suffix) if DIRECT_TEXT.contains(&suffix) => DsOcrPurpose::TextRecognition,
        _ => DsOcrPurpose::RichLayoutRecognition,
    }
}

#[cfg(test)]
mod tests {
    use super::{DeepSeekOcr, local_of, purpose_of};
    use crate::adapter::OcrAdapter;
    use crate::error::AdapterError;
    use crate::message::{Content, Role};
    use crate::vendors::schema::deepseek_ocr::{DsOcrPage, DsOcrPurpose};

    const RESULT: &str = "\n\n\n{\"id\":\"ocr-1\",\"object\":\"ocr.result\",\"created\":1735689600,\"purpose\":\"text_recognition\",\"page_count\":2,\"pages\":[{\"index\":0,\"text\":\"first\",\"finish_reason\":\"stop\"},{\"index\":1,\"text\":\"second\",\"finish_reason\":\"length\"}],\"usage\":{\"input_tokens\":120,\"output_tokens\":30,\"total_tokens\":150}}";

    #[test]
    fn the_path_is_the_endpoint_the_document_publishes() {
        assert_eq!(DeepSeekOcr.endpoint(), "/v1/tools/ocr");
    }

    fn parsed(data: &[u8]) -> Vec<DsOcrPage> {
        DeepSeekOcr
            .parse_response(data)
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
        let message = DeepSeekOcr
            .parse_response(RESULT.as_bytes())
            .expect("parse");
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
        let error = DeepSeekOcr
            .parse_response(
                br#"{"error":{"message":"OCR did not finish in time","type":"timeout","param":null,"code":"ocr_timeout"}}"#,
            )
            .expect_err("refuse the error body");
        assert!(matches!(error, AdapterError::Refused { code: Some(_), .. }));
        assert!(error.to_string().contains("OCR did not finish in time"));
    }

    #[test]
    fn the_purpose_follows_the_suffix() {
        assert_eq!(purpose_of("report.docx"), DsOcrPurpose::TextRecognition);
        assert_eq!(purpose_of("report.doc"), DsOcrPurpose::TextRecognition);
        assert_eq!(purpose_of("deck.PPTX"), DsOcrPurpose::TextRecognition);
        assert_eq!(purpose_of("deck.ppt"), DsOcrPurpose::TextRecognition);
        assert_eq!(purpose_of("scan.pdf"), DsOcrPurpose::RichLayoutRecognition);
        assert_eq!(purpose_of("scan.png"), DsOcrPurpose::RichLayoutRecognition);
        assert_eq!(purpose_of("notes"), DsOcrPurpose::RichLayoutRecognition);
    }

    #[test]
    fn content_without_a_source_is_refused() {
        let error = local_of(&Content::new_file("JVBERg==", None)).expect_err("refuse the content");

        assert!(matches!(error, AdapterError::Unsupported(_)));
    }
}
