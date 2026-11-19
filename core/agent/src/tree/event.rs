use super::{JobId, NodeId, Phase};
use crate::block::BlockDelta;
use wind_ai::{Content, Message};

/// 对外事件
#[derive(Debug, Clone)]
pub enum TreeEvent {
    NodeCreated {
        node: NodeId,
        parent: Option<NodeId>,
    },
    PhaseChanged {
        node: NodeId,
        to: Phase,
    },
    Sealed {
        root: NodeId,
    },
}

#[derive(Debug)]
pub enum Event {
    /// todo: 派生子任务,先创建子节点
    Spawn {
        /// 子任务路由, 未指定时默认走 LLM 路由
        router_name: Option<String>,
        parent: Option<NodeId>,
        input: Vec<Content>,
        detached: bool,
    },
    /// todo: 任务入队,node seal时开始任务
    Enqueue {
        node: NodeId,
        input: Vec<Content>,
    },
    /// todo: 一个节点继续运行,
    /// 1. tool_call_id 和 结果映射还未定
    /// 2. 除了node还需要什么字段
    Resume {
        node: NodeId,
    },
    /// todo: 任意节点可以单独取消, 其子节点全部取消,本身的取消结果发送给父节点
    CancelRequest {
        node: NodeId,
    },
    /// todo: 节点暂停, 现有Node property是否够
    Suspended {
        node: NodeId,
        job: JobId,
    },
    /// todo: 还需要么
    // Spawned {
    //     node: NodeId,
    //     job: JobId,
    //     input: Vec<Content>,
    // },
    /// todo: 一次任务完成后
    /// 1. 找出content是否有工具调用, 有时进入工具调用effect逻辑, 工具调用 有几种: 外部mcp,内部tool_call.
    /// TOOL_SPAWN_AGENT是系统预留关键字,有这个时spawn子实例,相当于借助大模型的tool_call机制实现spawn,
    /// 这时候是一次llm请求型子任务
    /// 2. 普通tool_call,mcp call 是工具调用型子任务
    ///
    /// 子任务分为sync和background型,
    ///
    /// 父节点的result 有 call_id->(tool_name,arguments)映射,
    ///
    /// 没有工具调用直接结束
    ///
    /// 现在不需要deliver投递概念,节点完成任务后将自己的结果放入result, 父节点自己取,
    ///
    /// 父节点知道所有类型的任务结果类型:比如,如果是工具调用结果,那么就拼接一个role:tool到上下文,如果是spawn结果,
    /// 那么将结果作为下次运行的输入
    Completed {
        node: NodeId,
        job: JobId,
        result: Message,
    },
    Failed {
        node: NodeId,
        job: Option<JobId>,
        error: String,
    },
    Partial {
        node: NodeId,
        job: JobId,
        delta: Vec<BlockDelta>,
    },
    Aborted {
        node: NodeId,
        job: JobId,
    },
    Recovered {
        node: NodeId,
    },
}

impl Event {
    pub fn node(&self) -> Option<NodeId> {
        match self {
            Event::Spawn { parent, .. } => Some(*parent)?,
            Event::Enqueue { node, .. }
            | Event::Resume { node, .. }
            | Event::CancelRequest { node, .. }
            | Event::Suspended { node, .. }
            // | Event::Spawned { node, .. }
            | Event::Completed { node, .. }
            | Event::Failed { node, .. }
            | Event::Aborted { node, .. }
            | Event::Partial { node,.. }
            | Event::Recovered { node } => Some(*node),
        }
    }

    /// todo: Partial是否需要
    pub fn reopens(&self) -> bool {
        matches!(self, Event::Spawn { .. } | Event::Enqueue { .. })
    }
    /// todo: Partial是否需要
    pub fn bypasses_entry_absorption(&self) -> bool {
        matches!(self, Event::CancelRequest { .. } | Event::Recovered { .. })
    }
}

#[derive(Debug)]
pub enum Effect {
    // Persist
    /// TODO: 取出node的pending并开始任务
    Launch {
        node: NodeId,
    },
    Stop {
        node: NodeId,
        job: JobId,
    },
    Publish(TreeEvent),
}
