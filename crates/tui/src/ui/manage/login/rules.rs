use crate::ui::{REASONS, Reason};
use ai::{AdapterType, Provider};
use serde_json::{Map, Value, json};

pub(super) fn rules(provider: Provider, adapter: AdapterType) -> Value {
    match (provider, adapter) {
        (_, AdapterType::DeepSeekOcr) => return json!([]),
        (Provider::HuaweiMaaS, AdapterType::OpenAIResponses) => {
            return json!([{"kind":"remove", "path":Reason::KEY}]);
        }
        _ => (),
    }
    let mappings: Map<_, _> = REASONS
        .iter()
        .map(|&level| (level.label().into(), parameters(provider, adapter, level)))
        .collect();
    json!([{
        "kind": "map_value",
        "path": Reason::KEY,
        "mappings": mappings,
        "default": {},
        "remove_source": true
    }])
}

fn parameters(provider: Provider, adapter: AdapterType, level: Reason) -> Value {
    use Provider::*;
    use Reason::{High, Low, Max, Medium, XHigh};

    let thinking = level != Reason::None;
    let mode = if thinking { "enabled" } else { "disabled" };
    let effort = match (provider, level) {
        (OpenAI | Qwen, Max) => XHigh,
        (DeepSeek, Medium | XHigh) => High,
        (MiniMax | Kimi | Zhipu, Reason::None) => Low,
        (IFlytekSpark | Kimi | Zhipu, XHigh) => Max,
        (Kimi | Zhipu, Medium) => High,
        _ => level,
    };
    match (provider, adapter) {
        (BaiduQianfan, _) | (XiaomiMiMo | HuaweiMaaS, AdapterType::OpenAICompletion) => {
            json!({"thinking":{"type":mode}})
        }
        (_, AdapterType::OpenAIResponses) => json!({"reasoning":{"effort":effort.label()}}),
        (SiliconFlow, _) => json!({"enable_thinking":thinking}),
        (DeepSeek, _) => {
            let mut params = json!({"thinking":{"type":mode}});
            if thinking {
                params["reasoning_effort"] = json!(effort.label());
            }
            params
        }
        (Qwen, _) => {
            let budget = match level {
                Low => 4_096,
                Medium => 16_384,
                High => 32_768,
                XHigh => 65_536,
                Reason::None | Max => return json!({"enable_thinking":thinking}),
            };
            json!({"enable_thinking":true,"thinking_budget":budget})
        }
        _ => json!({"reasoning_effort":effort.label()}),
    }
}

#[cfg(test)]
mod tests {
    use super::{REASONS, Reason, rules};
    use ai::AdapterType::{self, DeepSeekOcr, OpenAICompletion, OpenAIResponses};
    use ai::Provider::{self, *};
    use rule::{EvalContext, RuleSet};
    use serde_json::{Value, json};

    fn apply(provider: Provider, adapter: AdapterType, mut body: Value) -> Value {
        let rules = RuleSet::from_json(&rules(provider, adapter).to_string()).unwrap();
        rules.apply(&mut body, &EvalContext::new()).unwrap();
        body
    }

    #[test]
    fn original_presets_translate_and_remove_the_ui_level() {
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
            (OpenAI, openai),
            (DeepSeek, deepseek),
            (Qwen, openai),
            (Kimi, required),
            (Zhipu, required),
        ] {
            for ((level, effort), budget) in REASONS.iter().zip(efforts).zip(budgets) {
                let thinking = *level != Reason::None;
                let level = level.label();
                let body = json!({"reason":level});
                assert_eq!(
                    apply(provider, OpenAIResponses, body.clone()),
                    json!({"reasoning":{"effort":effort}}),
                    "{provider:?} {level}"
                );
                let mut expected = json!({"reasoning_effort":effort});
                if provider == Qwen {
                    expected = json!({"enable_thinking":thinking});
                    if let Some(budget) = budget {
                        expected["thinking_budget"] = json!(budget);
                    }
                } else if provider == DeepSeek {
                    if !thinking {
                        expected = json!({"thinking":{"type":"disabled"}});
                    } else {
                        expected["thinking"] = json!({"type":"enabled"});
                    }
                }
                assert_eq!(
                    apply(provider, OpenAICompletion, body),
                    expected,
                    "{provider:?} {level}"
                );
            }
        }
    }

    #[test]
    fn presets_use_the_thinking_controls_of_the_selected_protocol() {
        for (provider, adapter) in [
            (BaiduQianfan, OpenAIResponses),
            (BaiduQianfan, OpenAICompletion),
            (XiaomiMiMo, OpenAICompletion),
            (HuaweiMaaS, OpenAICompletion),
        ] {
            for (level, mode) in [("none", "disabled"), ("medium", "enabled")] {
                assert_eq!(
                    apply(provider, adapter, json!({"reason":level})),
                    json!({"thinking":{"type":mode}})
                );
            }
        }
        for (provider, level, effort) in [
            (MiniMax, "none", "low"),
            (IFlytekSpark, "xhigh", "max"),
            (XiaomiMiMo, "medium", "medium"),
            (VolcengineArk, "high", "high"),
            (TencentTokenHub, "low", "low"),
        ] {
            assert_eq!(
                apply(provider, OpenAIResponses, json!({"reason":level})),
                json!({"reasoning":{"effort":effort}})
            );
        }
        assert_eq!(
            apply(
                HuaweiMaaS,
                OpenAIResponses,
                json!({"reason":"medium","stream":true})
            ),
            json!({"stream":true})
        );
        assert_eq!(
            apply(SiliconFlow, OpenAICompletion, json!({"reason":"none"})),
            json!({"enable_thinking":false})
        );
    }

    #[test]
    fn existing_config_is_preserved_and_ocr_has_no_rules() {
        let body = json!({"stream":true, "reasoning":{"summary":"auto"}});
        assert_eq!(apply(OpenAI, OpenAIResponses, body.clone()), body);
        let mut input = body.clone();
        input["reason"] = json!("max");
        let mut expected = body;
        expected["reasoning"]["effort"] = json!("xhigh");
        assert_eq!(apply(OpenAI, OpenAIResponses, input), expected);
        assert_eq!(rules(DeepSeek, DeepSeekOcr), json!([]));
    }
}
