use super::{Node, Spawn};
use crate::context::{Context, Kind};
use serde::Serialize;

#[derive(Default, Clone, Debug, Serialize, PartialEq)]
pub struct TokenUsage {
    pub model_calls: u64,
    pub measured_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cached_input_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub uncached_input_tokens: Option<u64>,
    pub cache_hit_rate: Option<f64>,
    pub net_tokens: Option<u64>,
}

impl Node {
    pub fn model_replies(&self) -> impl Iterator<Item = &Context> {
        let model = !self.spawn().is_some_and(Spawn::is_call);
        self.contexts().entries().iter().filter(move |entry| {
            let Kind::Message {
                data, stop_reason, ..
            } = &entry.data
            else {
                return false;
            };
            model
                && entry.node == self.id()
                && data.role.is_assistant()
                && (stop_reason.is_end() || data.meta.usage.is_some())
        })
    }

    pub fn usage(&self) -> TokenUsage {
        TokenUsage::collect([self])
    }
}

impl TokenUsage {
    pub fn collect<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> Self {
        let mut usage = Self::default();
        let mut reads = Some(0u64);
        let mut writes = Some(0u64);
        for entry in nodes.into_iter().flat_map(Node::model_replies) {
            if entry.model_run().is_some_and(|run| !run.is_llm) {
                continue;
            }
            usage.model_calls += 1;
            let Some(value) = entry.message_data().and_then(|message| message.meta.usage) else {
                continue;
            };
            let (Ok(input), Ok(output)) = (
                u64::try_from(value.input_tokens),
                u64::try_from(value.output_tokens),
            ) else {
                continue;
            };
            usage.measured_calls += 1;
            usage.input_tokens += input;
            usage.output_tokens += output;
            let add = |sum: Option<u64>, tokens: Option<i32>| {
                let token_count = match tokens {
                    Some(value) => u64::try_from(value).ok()?,
                    None if input == 0 => 0,
                    None => return None,
                };
                (token_count <= input).then_some(sum? + token_count)
            };
            reads = add(reads, value.cached_input_tokens);
            writes = add(writes, value.cache_write_tokens);
        }
        usage.total_tokens = usage.input_tokens + usage.output_tokens;
        if usage.measured_calls != 0 && usage.measured_calls == usage.model_calls {
            usage.cached_input_tokens = reads;
            usage.cache_write_tokens = writes;
            usage.uncached_input_tokens = reads.map(|count| usage.input_tokens - count);
            usage.net_tokens = reads.map(|count| usage.total_tokens - count);
            if usage.input_tokens > 0 {
                usage.cache_hit_rate = reads.map(|count| count as f64 / usage.input_tokens as f64);
            }
        }
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::{Node, TokenUsage};
    use crate::context::{Context, Kind, ModelId, ModelRun, StopReason};
    use crate::tree::Phase;
    use ai::{Content, Message, Role, Usage};

    fn node() -> Node {
        let mut node = Node::new(1, None, Phase::Done);
        node.push_context(Context::message(
            1,
            Message::new(Role::User, vec![Content::new_text("task")]),
        ));
        node
    }

    fn reply(node: &mut Node, usage: Option<Usage>, is_llm: bool, reason: StopReason) {
        let mut message = Message::new(Role::Assistant, vec![Content::new_text("reply")]);
        message.meta.usage = usage;
        let mut entry = Context::message_with(node.id(), message, reason);
        entry.parent_id = node.anchor().map(str::to_owned);
        if let Kind::Message { model, .. } = &mut entry.data {
            *model = Some(ModelRun {
                id: ModelId {
                    source: "demo".into(),
                    name: if is_llm { "chat" } else { "ocr" }.into(),
                },
                is_llm,
            });
        }
        assert!(node.push_context(entry));
    }

    #[test]
    fn unknown_invalid_and_explicit_zero_reads_are_distinguished() {
        for reads in [None, Some(-1), Some(11), Some(0), Some(3)] {
            let mut node = node();
            reply(
                &mut node,
                Some(Usage {
                    input_tokens: 10,
                    output_tokens: 2,
                    cached_input_tokens: reads,
                    cache_write_tokens: Some(2),
                }),
                true,
                StopReason::End,
            );
            let totals = TokenUsage::collect([&node]);
            let valid = reads
                .and_then(|value| u64::try_from(value).ok())
                .filter(|&value| value <= 10);
            assert_eq!(totals.cached_input_tokens, valid);
            assert_eq!(
                totals.cache_hit_rate,
                valid.map(|value| value as f64 / 10.0)
            );
            assert_eq!(totals.net_tokens, valid.map(|value| 12 - value));
            assert_eq!(totals.cache_write_tokens, Some(2));
            assert_eq!(totals.total_tokens, 12);
        }
    }

    #[test]
    fn totals_widen_before_summing_and_keep_only_measured_interruptions_and_llm_calls() {
        let mut node = node();
        let usage = Some(Usage {
            input_tokens: i32::MAX,
            output_tokens: i32::MAX,
            cached_input_tokens: Some(i32::MAX),
            cache_write_tokens: Some(0),
        });
        for reason in [StopReason::End, StopReason::Aborted, StopReason::Failed] {
            reply(&mut node, usage, true, reason);
        }
        reply(&mut node, usage, false, StopReason::End);
        for reason in [StopReason::Denied, StopReason::Aborted, StopReason::Failed] {
            reply(&mut node, None, true, reason);
        }
        let totals = node.usage();
        let wide = u64::try_from(i32::MAX).unwrap() * 3;
        assert!(wide > u64::from(u32::MAX));
        assert_eq!(totals.model_calls, 3);
        assert_eq!(totals.measured_calls, 3);
        assert_eq!(totals.input_tokens, wide);
        assert_eq!(totals.output_tokens, wide);
        assert_eq!(totals.cached_input_tokens, Some(wide));
        assert_eq!(totals.net_tokens, Some(wide));
        assert_eq!(totals.total_tokens, wide * 2);
    }
}
