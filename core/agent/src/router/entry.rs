use crate::error::{CoreError, Result};
use crate::jobs::TOOL_CALL_TIMEOUT;
use crate::tool::{BuiltinCaller, McpCaller, ModRuntime, Spec, arguments_schema, check_name};
use jsonschema::Validator;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use tokio::time::timeout;
use wind_ai::{Content, FunctionTool, Model, Tools};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteSource {
    Host,
    Mod(String),
    External,
}

impl RouteSource {
    pub(super) fn priority(&self) -> u8 {
        match self {
            Self::Host => 0,
            Self::Mod(_) => 1,
            Self::External => 2,
        }
    }
}

#[derive(Clone)]
pub struct ToolInput {
    schema: Value,
    validator: OnceLock<std::result::Result<Validator, String>>,
}

impl ToolInput {
    fn new(schema: Option<Value>) -> Self {
        Self {
            schema: schema.unwrap_or(Value::Bool(true)),
            validator: OnceLock::new(),
        }
    }

    fn validator(&self) -> Result<&Validator> {
        self.validator
            .get_or_init(|| {
                jsonschema::validator_for(&self.schema).map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(|error| CoreError::Denied(format!("invalid tool schema: {error}")))
    }
}

#[derive(Clone)]
pub enum RouteKind {
    Capability(Model),
    Builtin {
        caller: Arc<dyn BuiltinCaller>,
        input: ToolInput,
    },
    Mcp {
        caller: Arc<dyn McpCaller>,
        tool: String,
        input: ToolInput,
    },
    Mod {
        runtime: Option<Arc<dyn ModRuntime>>,
        module: String,
        function: String,
        input: ToolInput,
    },
}

#[derive(Clone)]
pub struct Route {
    pub name: String,
    pub description: String,
    pub visible: bool,
    /// 是否允许模型选择运行模式
    ///
    /// 开启后可选择同步或后台执行，关闭或未指定时同步执行
    pub mode: bool,
    /// 是否允许模型选择继承父节点上下文
    ///
    /// 开启后可选择复制父节点上下文，关闭或未指定时不复制
    pub fork: bool,
    /// 是否允许模型根据上下文决定本次调用需要审批
    ///
    /// 开启后可请求人工审批，未请求或明确选择 false 时直接执行
    pub approval: bool,
    pub kind: RouteKind,
}

impl Route {
    fn new(name: String, description: String, kind: RouteKind) -> Self {
        Self {
            name,
            description,
            kind,
            visible: true,
            mode: true,
            fork: false,
            approval: true,
        }
    }

    pub fn capability(
        name: impl Into<String>,
        description: impl Into<String>,
        model: Model,
    ) -> Self {
        Self::new(
            name.into(),
            description.into(),
            RouteKind::Capability(model),
        )
    }

    pub fn builtin(caller: Arc<dyn BuiltinCaller>) -> Self {
        let mode = caller.mode();
        let fork = caller.fork();
        let input = ToolInput::new(caller.parameters());
        Self {
            mode,
            fork,
            ..Self::new(
                caller.name().to_owned(),
                caller.description().to_owned(),
                RouteKind::Builtin { caller, input },
            )
        }
    }

    pub fn mcp(spec: Spec, caller: Arc<dyn McpCaller>) -> Self {
        let mode = caller.mode();
        let fork = caller.fork();
        let tool = spec.name.clone();
        let input = ToolInput::new(spec.parameters.map(Into::into));
        Self {
            mode,
            fork,
            ..Self::new(
                spec.name,
                spec.description,
                RouteKind::Mcp {
                    caller,
                    tool,
                    input,
                },
            )
        }
    }

    pub async fn discover_mcp(caller: Arc<dyn McpCaller>) -> Result<Vec<Self>> {
        let specs = timeout(TOOL_CALL_TIMEOUT, caller.list_tools())
            .await
            .map_err(|_| CoreError::Denied("MCP tool discovery timed out".into()))??;
        Ok(specs
            .into_iter()
            .map(|spec| Self::mcp(spec, Arc::clone(&caller)))
            .collect())
    }

    pub fn module(
        spec: Spec,
        module: impl Into<String>,
        function: impl Into<String>,
        runtime: Option<Arc<dyn ModRuntime>>,
    ) -> Self {
        Self::new(
            spec.name,
            spec.description,
            RouteKind::Mod {
                runtime,
                module: module.into(),
                function: function.into(),
                input: ToolInput::new(spec.parameters.map(Into::into)),
            },
        )
    }

    pub fn is_capability(&self) -> bool {
        matches!(self.kind, RouteKind::Capability(_))
    }

    fn tool_input(&self) -> Option<&ToolInput> {
        match &self.kind {
            RouteKind::Capability(_) => None,
            RouteKind::Builtin { input, .. }
            | RouteKind::Mcp { input, .. }
            | RouteKind::Mod { input, .. } => Some(input),
        }
    }

    pub fn validate_params(&self, params: &Value) -> Result<()> {
        if let Some(input) = self.tool_input() {
            input
                .validator()?
                .validate(params)
                .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))
        } else {
            let contents: Vec<Content> =
                serde_json::from_value(params.clone()).map_err(|error| {
                    CoreError::Denied(format!("invalid capability params: {error}"))
                })?;
            if contents.is_empty() {
                return Err(CoreError::Denied("empty capability params".into()));
            }
            Ok(())
        }
    }

    pub(super) fn check(&self, source: &RouteSource) -> Result<()> {
        check_name(&self.name)?;
        if !matches!(
            (source, &self.kind),
            (
                RouteSource::Host,
                RouteKind::Capability(_) | RouteKind::Builtin { .. }
            ) | (
                RouteSource::Mod(_),
                RouteKind::Mcp { .. } | RouteKind::Mod { .. }
            ) | (RouteSource::External, RouteKind::Capability(_))
        ) {
            return Err(CoreError::Denied(format!(
                "route {} cannot be provided by {source:?}",
                self.name
            )));
        }
        if self.is_capability() && self.description.trim().is_empty() {
            return Err(CoreError::Denied(format!(
                "capability {} requires a description",
                self.name
            )));
        }
        if let Some(input) = self.tool_input() {
            input.validator()?;
        }
        Ok(())
    }

    pub(super) fn declaration(&self) -> Tools {
        let schema = self.tool_input().map_or_else(
            || {
                let mut schema = Content::input_schema();
                schema.insert("minItems".into(), Value::from(1));
                schema.into()
            },
            |input| input.schema.clone(),
        );
        Tools::Function(FunctionTool {
            name: self.name.clone(),
            description: Some(self.description.clone()),
            parameters: Some(arguments_schema(schema, self.mode, self.fork, self.approval).into()),
        })
    }

    pub(crate) async fn call(&self, arguments: Value) -> Result<Value> {
        match &self.kind {
            RouteKind::Builtin { caller, .. } => caller.call(arguments).await,
            RouteKind::Mcp { caller, tool, .. } => caller.call(tool, arguments).await,
            RouteKind::Mod {
                runtime: Some(runtime),
                module,
                function,
                ..
            } => runtime.call(module, function, arguments).await,
            RouteKind::Mod { runtime: None, .. } => {
                Err(CoreError::Internal("Mod runtime is not implemented".into()))
            }
            RouteKind::Capability(_) => Err(CoreError::Internal(
                "capability cannot execute a JSON tool call".into(),
            )),
        }
    }
}
