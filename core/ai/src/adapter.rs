use super::error::AdapterError;
use super::eventsource::Event;
use super::message::{Delta, Message};
use super::model::ChatModel;
use crate::tool::Tools;
use crate::vendors::{openai_completion, openai_responses};
use serde::{Deserialize, Serialize};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::AsRefStr,
    strum::EnumString,
    schemars::JsonSchema,
)]
pub enum AdapterType {
    #[serde(rename = "openai_completion")]
    #[strum(serialize = "openai_completion")]
    OpenAICompletion,

    #[serde(rename = "openai_response")]
    #[strum(serialize = "openai_response")]
    OpenAIResponse,
}

impl std::fmt::Display for AdapterType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

pub trait ChatAdapter: Send + Sync {
    fn path(&self) -> &'static str;

    fn build_request(
        &self,
        model: &ChatModel,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<serde_json::Value, AdapterError>;

    fn parse_response(&self, data: &[u8]) -> Result<Message, AdapterError>;

    fn parse_stream_chunk(&self, event: &Event) -> Result<Option<Delta>, AdapterError>;
}

pub fn adapter_of(kind: AdapterType) -> Box<dyn ChatAdapter> {
    match kind {
        AdapterType::OpenAICompletion => Box::new(openai_completion::OpenAICompletion),
        AdapterType::OpenAIResponse => Box::new(openai_responses::OpenAIResponse),
    }
}

#[cfg(test)]
mod tests {
    use super::{AdapterType, adapter_of};

    #[test]
    fn an_adapter_type_parses_from_its_serialized_literal() {
        assert_eq!(
            "openai_completion".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAICompletion
        );
        assert_eq!(
            "openai_response".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAIResponse
        );
    }

    #[test]
    fn an_unknown_adapter_name_is_refused_rather_than_defaulted() {
        "openai-chat"
            .parse::<AdapterType>()
            .expect_err("reject the unknown name");
    }

    #[test]
    fn each_kind_resolves_to_its_own_path() {
        assert_eq!(
            adapter_of(AdapterType::OpenAICompletion).path(),
            "/chat/completions"
        );
        assert_eq!(adapter_of(AdapterType::OpenAIResponse).path(), "/responses");
    }
}
