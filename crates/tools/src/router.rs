use super::{
    BUILTIN_SOURCE, CallCtx, DEFAULT_TIMEOUT, Result, Tool, ToolCapabilities, ToolError,
    ToolRequest, ToolStream, once,
};
use jsonschema::Validator;
use schemars::{JsonSchema, Schema, schema_for};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::OnceLock;
use std::time::Duration;

pub type ToolHandler<S> =
    dyn for<'a> Fn(&'a S, Value, CallCtx) -> Result<ToolStream<'a>> + Send + Sync;

pub struct ToolRoute<S> {
    tool: Tool,
    call: Box<ToolHandler<S>>,
    timeout: fn(&ToolRequest) -> Duration,
    validator: OnceLock<Result<Validator>>,
    enabled: bool,
}

impl<S> ToolRoute<S> {
    pub fn new<P: DeserializeOwned + JsonSchema>(
        server: &str,
        name: &str,
        description: &str,
        capabilities: ToolCapabilities,
        call: impl for<'a> Fn(&'a S, P, CallCtx) -> Result<ToolStream<'a>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            tool: Tool {
                source: BUILTIN_SOURCE.to_owned(),
                server_name: server.to_owned(),
                tool_name: name.to_owned(),
                description: description.to_owned(),
                input: Some(schema_for!(P)),
                capabilities,
            },
            call: Box::new(move |service, arguments, ctx| {
                let params = serde_json::from_value(arguments)
                    .map_err(|e| ToolError::Denied(format!("invalid tool arguments: {e}")))?;
                call(service, params, ctx)
            }),
            timeout: |_| DEFAULT_TIMEOUT,
            validator: OnceLock::new(),
            enabled: true,
        }
    }

    pub fn with_input_description(mut self, description: &str) -> Self {
        if let Some(schema) = &mut self.tool.input {
            schema.insert("description".into(), description.into());
        }
        self
    }

    pub fn with_timeout(mut self, timeout: fn(&ToolRequest) -> Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn tool(&self) -> &Tool {
        &self.tool
    }

    fn validate(&self, arguments: &Value) -> Result<()> {
        if let Some(input) = &self.tool.input {
            let validator = self
                .validator
                .get_or_init(|| compile(input))
                .as_ref()
                .map_err(Clone::clone)?;
            validate(validator, arguments)?;
        }
        Ok(())
    }
}

pub struct ToolRouter<S> {
    routes: BTreeMap<String, ToolRoute<S>>,
}

impl<S> Default for ToolRouter<S> {
    fn default() -> Self {
        Self {
            routes: BTreeMap::new(),
        }
    }
}

impl<S> ToolRouter<S> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_from_routes(routes: impl IntoIterator<Item = ToolRoute<S>>) -> Result<Self> {
        let mut router = Self::new();
        for route in routes {
            router.add_route(route)?;
        }
        Ok(router)
    }

    pub fn add_route(&mut self, route: ToolRoute<S>) -> Result<()> {
        match self.routes.entry(route.tool.tool_name.clone()) {
            Entry::Occupied(entry) => Err(duplicate(entry.key())),
            Entry::Vacant(entry) => {
                entry.insert(route);
                Ok(())
            }
        }
    }

    pub fn merge(&mut self, other: Self) -> Result<()> {
        if let Some(name) = other
            .routes
            .keys()
            .find(|name| self.routes.contains_key(*name))
        {
            return Err(duplicate(name));
        }
        self.routes.extend(other.routes);
        Ok(())
    }

    pub fn remove_route(&mut self, name: &str) -> Option<ToolRoute<S>> {
        self.routes.remove(name)
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> bool {
        let Some(route) = self.routes.get_mut(name) else {
            return false;
        };
        std::mem::replace(&mut route.enabled, enabled) != enabled
    }

    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.routes
            .get(name)
            .filter(|route| route.enabled)
            .map(ToolRoute::tool)
    }

    pub fn list_all(&self) -> Vec<Tool> {
        self.routes
            .values()
            .filter(|route| route.enabled)
            .map(|route| route.tool.clone())
            .collect()
    }

    fn resolve(&self, request: &ToolRequest) -> Result<&ToolRoute<S>> {
        self.routes
            .get(&request.tool_name)
            .filter(|route| route.enabled && request.matches(&route.tool))
            .ok_or_else(|| request.unknown())
    }

    pub fn timeout(&self, request: &ToolRequest) -> Result<Duration> {
        let route = self.resolve(request)?;
        Ok((route.timeout)(request))
    }

    pub fn validate(&self, request: &ToolRequest) -> Result<()> {
        self.resolve(request)?.validate(&request.arguments)
    }

    pub fn call<'a>(&self, service: &'a S, request: ToolRequest, ctx: CallCtx) -> ToolStream<'a> {
        let result = self.resolve(&request).and_then(|route| {
            route.validate(&request.arguments)?;
            (route.call)(service, request.arguments, ctx)
        });
        result.unwrap_or_else(|error| once(async move { Err(error) }))
    }
}

fn duplicate(name: &str) -> ToolError {
    ToolError::Internal(format!("duplicate tool: {name}"))
}

pub(super) fn compile(input: &Schema) -> Result<Validator> {
    jsonschema::validator_for(input.as_value())
        .map_err(|error| ToolError::Denied(format!("invalid tool schema: {error}")))
}

pub(super) fn validate(validator: &Validator, arguments: &Value) -> Result<()> {
    validator
        .validate(arguments)
        .map_err(|error| ToolError::Denied(format!("invalid tool params: {error}")))
}
