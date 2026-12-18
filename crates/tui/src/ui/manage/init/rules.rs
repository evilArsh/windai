use crate::ui::REASONS;
use ai::AdapterType;
use serde_json::{Map, Value, json};

pub(super) fn rules(provider: &str, adapter: AdapterType) -> Value {
    if !adapter.is_llm() {
        return json!([]);
    }
    let mappings: Map<_, _> = REASONS
        .into_iter()
        .map(|level| (level.into(), parameters(provider, adapter, level)))
        .collect();
    json!([{
        "kind": "map_value",
        "path": "reason",
        "mappings": mappings,
        "default": {},
        "remove_source": true
    }])
}

fn parameters(provider: &str, adapter: AdapterType, level: &str) -> Value {
    let effort = match (provider, level) {
        ("OpenAI" | "Qwen", "max") => "xhigh",
        ("DeepSeek", "medium" | "xhigh") => "high",
        // Kimi K3.1 Pro and GLM-5.4 always use reasoning.
        ("Kimi" | "Zhipu", "none") => "low",
        ("Kimi" | "Zhipu", "medium") => "high",
        ("Kimi" | "Zhipu", "xhigh") => "max",
        _ => level,
    };
    if adapter == AdapterType::OpenAIResponses {
        return json!({"reasoning": {"effort": effort}});
    }
    match provider {
        "DeepSeek" if level == "none" => json!({"thinking": {"type": "disabled"}}),
        "DeepSeek" => json!({"thinking": {"type": "enabled"}, "reasoning_effort": effort}),
        // Qwen3.7 Plus uses a thinking budget for Chat Completions.
        "Qwen" => {
            let budget = match level {
                "none" => return json!({"enable_thinking": false}),
                "low" => 4_096,
                "medium" => 16_384,
                "high" => 32_768,
                "xhigh" => 65_536,
                _ => return json!({"enable_thinking": true}),
            };
            json!({"enable_thinking": true, "thinking_budget": budget})
        }
        _ => json!({"reasoning_effort": effort}),
    }
}

#[cfg(test)]
mod tests {
    use super::{REASONS, rules};
    use ai::AdapterType::{self, DeepSeekOcr, OpenAICompletion, OpenAIResponses};
    use rule::{EvalContext, RuleSet};
    use serde_json::{Value, json};

    fn apply(provider: &str, adapter: AdapterType, mut body: Value) -> Value {
        let rules = RuleSet::from_json(&rules(provider, adapter).to_string()).unwrap();
        rules.apply(&mut body, &EvalContext::new()).unwrap();
        body
    }

    #[test]
    fn all_presets_translate_and_remove_the_ui_level() {
        let openai = ["none", "low", "medium", "high", "xhigh", "xhigh"];
        let deepseek = ["none", "low", "high", "high", "high", "max"];
        let required = ["low", "low", "high", "high", "max", "max"];
        let budgets = [
            None,
            Some(4096),
            Some(16384),
            Some(32768),
            Some(65536),
            None,
        ];
        for (provider, efforts) in [
            ("OpenAI", openai),
            ("DeepSeek", deepseek),
            ("Qwen", openai),
            ("Kimi", required),
            ("Zhipu", required),
        ] {
            for ((level, effort), budget) in REASONS.into_iter().zip(efforts).zip(budgets) {
                let body = json!({"reason":level});
                assert_eq!(
                    apply(provider, OpenAIResponses, body.clone()),
                    json!({"reasoning":{"effort":effort}}),
                    "{provider} {level}"
                );
                let mut expected = json!({"reasoning_effort":effort});
                if provider == "Qwen" {
                    expected = json!({"enable_thinking":level != "none"});
                    if let Some(budget) = budget {
                        expected["thinking_budget"] = json!(budget);
                    }
                } else if provider == "DeepSeek" {
                    if level == "none" {
                        expected = json!({"thinking":{"type":"disabled"}});
                    } else {
                        expected["thinking"] = json!({"type":"enabled"});
                    }
                }
                assert_eq!(
                    apply(provider, OpenAICompletion, body),
                    expected,
                    "{provider} {level}"
                );
            }
        }
    }

    #[test]
    fn existing_config_is_preserved_and_ocr_has_no_rules() {
        let body = json!({"stream":true, "reasoning":{"summary":"auto"}});
        assert_eq!(apply("OpenAI", OpenAIResponses, body.clone()), body);
        let mut input = body.clone();
        input["reason"] = json!("max");
        let mut expected = body;
        expected["reasoning"]["effort"] = json!("xhigh");
        assert_eq!(apply("OpenAI", OpenAIResponses, input), expected);
        assert_eq!(rules("DeepSeek", DeepSeekOcr), json!([]));
    }
}
