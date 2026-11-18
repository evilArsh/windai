use super::schema::deepseek_ocr::{
    FinishReason, OcrDocument, OcrErrorBody, OcrPage, OcrRequest, OcrResult, OcrResultPage,
};
use crate::client;
use crate::error::{AdapterError, ProviderError};
use crate::message::{Content, Message, Meta, Role, Usage};
use reqwest::header;
use reqwest::multipart::{Form, Part};
use serde_json::Value;

pub struct DeepSeekOcr;

impl DeepSeekOcr {
    pub fn path(&self) -> &'static str {
        "/v1/tools/ocr"
    }

    pub async fn once(
        &self,
        base_url: &str,
        endpoint: Option<&str>,
        api_key: &str,
        request: &OcrRequest,
    ) -> Result<Message, ProviderError> {
        let path = endpoint.unwrap_or_else(|| self.path());
        let url = client::endpoint_url(base_url, path)?;
        let response = client::post(&url, api_key)?
            .header(header::ACCEPT, "application/json")
            .multipart(self.build_request(request)?)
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

    fn build_request(&self, request: &OcrRequest) -> Result<Form, AdapterError> {
        let file = Part::bytes(request.file.content.clone()).file_name(request.file.name.clone());
        Ok(Form::new()
            .part("file", file)
            .text("purpose", request.purpose.to_string()))
    }

    pub fn parse_response(&self, data: &[u8]) -> Result<Message, AdapterError> {
        Ok(message_of(document_of(data)?))
    }
}

fn document_of(data: &[u8]) -> Result<OcrDocument, AdapterError> {
    let value: Value = serde_json::from_slice(data)?;
    if value.get("error").is_some() {
        let OcrErrorBody { error } = serde_json::from_value(value)?;
        return Err(AdapterError::Refused {
            message: error.message,
            code: error.code,
        });
    }
    let result: OcrResult = serde_json::from_value(value)?;
    Ok(OcrDocument {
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

fn message_of(document: OcrDocument) -> Message {
    for page in &document.pages {
        if page.truncated {
            log::warn!("ocr page {} stopped at the output limit", page.index);
        }
    }
    let meta = Meta {
        created_at: Some(document.created),
        usage: Some(document.usage),
    };
    Message {
        role: Role::User,
        content: vec![Content::new_ds_ocr(document)],
        meta,
    }
}

fn page_of(page: OcrResultPage) -> OcrPage {
    OcrPage {
        index: page.index,
        text: page.text,
        truncated: matches!(page.finish_reason, FinishReason::Length),
    }
}

#[cfg(test)]
mod tests {
    use super::DeepSeekOcr;
    use crate::error::AdapterError;
    use crate::message::{Content, Role};
    use crate::vendors::schema::deepseek_ocr::{OcrDocument, OcrPurpose};

    const RESULT: &str = "\n\n\n{\"id\":\"ocr-1\",\"object\":\"ocr.result\",\"created\":1735689600,\"purpose\":\"text_recognition\",\"page_count\":2,\"pages\":[{\"index\":0,\"text\":\"first\",\"finish_reason\":\"stop\"},{\"index\":1,\"text\":\"second\",\"finish_reason\":\"length\"}],\"usage\":{\"input_tokens\":120,\"output_tokens\":30,\"total_tokens\":150}}";

    #[test]
    fn the_path_is_the_endpoint_the_document_publishes() {
        assert_eq!(DeepSeekOcr.path(), "/v1/tools/ocr");
    }

    fn parsed(data: &[u8]) -> OcrDocument {
        DeepSeekOcr
            .parse_response(data)
            .expect("parse")
            .content
            .into_iter()
            .find_map(|content| match content {
                Content::DsOcr { document } => Some(document),
                _ => None,
            })
            .expect("an ocr block")
    }

    #[test]
    fn the_document_rides_along_as_one_block() {
        let message = DeepSeekOcr
            .parse_response(RESULT.as_bytes())
            .expect("parse");
        assert_eq!(message.role, Role::User);
        assert_eq!(message.content.len(), 1);
        assert_eq!(message.meta.created_at, Some(1_735_689_600));
        assert_eq!(
            message.meta.usage.map(|usage| usage.input_tokens),
            Some(120)
        );
    }

    #[test]
    fn keepalive_newlines_before_the_body_are_ignored() {
        let document = parsed(RESULT.as_bytes());
        assert_eq!(document.pages.len(), 2);
        assert_eq!(document.pages[0].text, "first");
        assert_eq!(document.purpose, OcrPurpose::TextRecognition);
        assert_eq!(document.usage.input_tokens, 120);
        assert_eq!(document.usage.output_tokens, 30);
    }

    #[test]
    fn a_page_that_stopped_at_the_limit_is_marked_truncated() {
        let document = parsed(RESULT.as_bytes());
        assert!(!document.pages[0].truncated);
        assert!(document.pages[1].truncated);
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
}
