use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use wind_ai::{Content, Delta, FunctionCall, Meta, Role, Usage};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
    #[serde(flatten)]
    pub meta: Meta,
}

// impl Message {
//     pub fn push_content(&mut self, content: Content) {
//         let mergeable = matches!(
//             content,
//             Content::Reasoning { .. }
//                 | Content::Text { .. }
//                 | Content::Audio { .. }
//                 | Content::ToolCallReq { .. }
//         );

//         if mergeable
//             && let Some(block) = self
//                 .content
//                 .iter_mut()
//                 .rev()
//                 .find(|block| discriminant(&block.content) == discriminant(&content))
//         {
//             block.absorb(content);
//             return;
//         }

//         let index = self
//             .content
//             .iter()
//             .map(|block| block.index)
//             .max()
//             .map_or(0, |index| index + 1);
//         self.content.push(Block::new(index, content));
//     }
// }

impl From<wind_ai::Message> for Message {
    fn from(message: wind_ai::Message) -> Self {
        let blocks = message
            .content
            .into_iter()
            .enumerate()
            .map(|(index, content)| Block::new(index as i64, content))
            .collect();

        Self {
            role: message.role,
            content: blocks,
            meta: message.meta,
        }
    }
}
impl From<Message> for wind_ai::Message {
    fn from(val: Message) -> Self {
        wind_ai::Message {
            role: val.role,
            content: val.content.into_iter().map(|c| c.content).collect(),
            meta: val.meta,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Block {
    pub index: i64,
    #[serde(flatten)]
    pub content: Content,
}

impl Block {
    pub fn new(index: i64, content: Content) -> Self {
        Self { index, content }
    }

    pub fn tag(&self) -> &str {
        self.content.as_ref()
    }

    pub fn tool_call(self) -> Option<FunctionCall> {
        match self.content {
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => Some(FunctionCall {
                call_id,
                name: call_name,
                arguments: call_arguments,
            }),
            _ => None,
        }
    }

    pub fn append_text(&mut self, fragment: &str) -> bool {
        if fragment.is_empty() {
            return false;
        }
        match &mut self.content {
            Content::Reasoning { content, .. } | Content::Text { content } => {
                content.push_str(fragment)
            }
            _ => return false,
        }
        true
    }

    pub fn append_arguments(&mut self, fragment: &str) -> bool {
        if fragment.is_empty() {
            return false;
        }
        let Content::ToolCallReq { call_arguments, .. } = &mut self.content else {
            return false;
        };
        call_arguments
            .get_or_insert_with(String::new)
            .push_str(fragment);
        true
    }

    pub fn append_audio(&mut self, fragment: &str) -> bool {
        if fragment.is_empty() {
            return false;
        }
        let Content::Audio { content, .. } = &mut self.content else {
            return false;
        };
        content.push_str(fragment);
        true
    }

    pub fn fill_signature(&mut self, signature: Option<String>) -> bool {
        let Content::Reasoning {
            signature: current, ..
        } = &mut self.content
        else {
            return false;
        };
        if current.is_none() && signature.is_some() {
            *current = signature;
            return true;
        }
        false
    }

    pub fn fill_audio(&mut self, format: Option<String>, transcript: Option<String>) -> bool {
        let Content::Audio {
            format: current_format,
            transcript: current_transcript,
            ..
        } = &mut self.content
        else {
            return false;
        };
        let mut changed = false;
        if current_format.is_none() && format.is_some() {
            *current_format = format;
            changed = true;
        }
        if current_transcript.is_none() && transcript.is_some() {
            *current_transcript = transcript;
            changed = true;
        }
        changed
    }

    pub fn fill_call(&mut self, call_id: String, call_name: String) -> bool {
        let Content::ToolCallReq {
            call_id: current_id,
            call_name: current_name,
            ..
        } = &mut self.content
        else {
            return false;
        };
        let mut changed = false;
        if current_id.is_empty() && !call_id.is_empty() {
            *current_id = call_id;
            changed = true;
        }
        if current_name.is_empty() && !call_name.is_empty() {
            *current_name = call_name;
            changed = true;
        }
        changed
    }

    /// 片段并入本块，返回内容是否发生变化
    pub fn absorb(&mut self, fragment: Content) -> bool {
        match fragment {
            Content::Reasoning { content, signature } => {
                self.fill_signature(signature) | self.append_text(&content)
            }
            Content::Text { content } => self.append_text(&content),
            Content::Audio {
                content,
                format,
                transcript,
                ..
            } => self.fill_audio(format, transcript) | self.append_audio(&content),
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
                ..
            } => {
                self.fill_call(call_id, call_name)
                    | call_arguments.is_some_and(|arguments| self.append_arguments(&arguments))
            }
            Content::Image { .. } | Content::File { .. } | Content::ToolCallRes { .. } => false,
        }
    }
}

/// 块对外的一次增量，不是累计内容
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BlockDelta {
    pub index: i64,
    #[serde(flatten)]
    pub content: Content,
}

pub struct BlockAbsorb {
    role: Role,
    blocks: Vec<Block>,
    keys: HashMap<(i32, Discriminant<Content>), usize>,
    meta: Meta,
}

impl BlockAbsorb {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            blocks: Vec::new(),
            keys: HashMap::new(),
            meta: Meta::default(),
        }
    }

    pub fn absorb(&mut self, delta: Delta) {
        self.consume(delta, false);
    }

    pub fn absorb_delta(&mut self, delta: Delta) -> Vec<BlockDelta> {
        self.consume(delta, true).unwrap_or_default()
    }

    fn consume(&mut self, delta: Delta, emit: bool) -> Option<Vec<BlockDelta>> {
        self.meta.merge(delta.meta);
        let mut changed = emit.then(|| Vec::with_capacity(delta.parts.len()));
        for (item, fragment) in delta.parts {
            if !self.carries(&fragment) {
                continue;
            }
            let key = (item, discriminant(&fragment));
            let Some(pos) = self.keys.get(&key).copied() else {
                let index = self.blocks.len() as i64;
                self.keys.insert(key, index as usize);
                if let Some(changed) = changed.as_mut() {
                    changed.push(BlockDelta {
                        index,
                        content: fragment.clone(),
                    });
                }
                self.blocks.push(Block::new(index, fragment));
                continue;
            };
            let index = self.blocks[pos].index;
            if let Some(changed) = changed.as_mut() {
                let copy = fragment.clone();
                if self.blocks[pos].absorb(fragment) {
                    changed.push(BlockDelta {
                        index,
                        content: copy,
                    });
                }
            } else {
                self.blocks[pos].absorb(fragment);
            }
        }
        changed
    }

    pub fn blocks(self) -> Vec<Block> {
        self.blocks
    }

    pub fn usage(&self) -> Option<Usage> {
        self.meta.usage
    }

    pub fn finish(self) -> Message {
        Message {
            role: self.role,
            content: self.blocks,
            meta: self.meta,
        }
    }

    fn carries(&self, fragment: &Content) -> bool {
        match fragment {
            Content::Reasoning { content, signature } => signature.is_some() || !content.is_empty(),
            Content::Text { content } | Content::Image { content } => !content.is_empty(),
            Content::File {
                content, source, ..
            } => content.as_ref().is_some_and(|content| !content.is_empty()) || source.is_some(),
            Content::Audio {
                content,
                format,
                transcript,
                ..
            } => format.is_some() || transcript.is_some() || !content.is_empty(),
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => {
                !call_id.is_empty()
                    || !call_name.is_empty()
                    || call_arguments
                        .as_ref()
                        .is_some_and(|arguments| !arguments.is_empty())
            }
            Content::ToolCallRes { .. } => true,
        }
    }
}
