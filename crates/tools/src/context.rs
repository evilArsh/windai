use super::{Result, ToolError};
use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone)]
pub struct Extensions(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

impl Extensions {
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: Arc<T>) {
        self.0.insert(TypeId::of::<T>(), value);
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.0.get(&TypeId::of::<T>())?.clone().downcast().ok()
    }
}

#[derive(Clone)]
pub struct CallCtx {
    pub node: i64,
    pub call_id: String,
    pub cancel: CancellationToken,
    pub deadline: Instant,
    pub extensions: Extensions,
}

pub trait FromCallCtx: Sized {
    fn from_call_ctx(ctx: &CallCtx) -> Result<Self>;
}

impl FromCallCtx for CallCtx {
    fn from_call_ctx(ctx: &CallCtx) -> Result<Self> {
        Ok(ctx.clone())
    }
}

impl FromCallCtx for CancellationToken {
    fn from_call_ctx(ctx: &CallCtx) -> Result<Self> {
        Ok(ctx.cancel.clone())
    }
}

impl FromCallCtx for Instant {
    fn from_call_ctx(ctx: &CallCtx) -> Result<Self> {
        Ok(ctx.deadline)
    }
}

impl<T: Send + Sync + 'static> FromCallCtx for Arc<T> {
    fn from_call_ctx(ctx: &CallCtx) -> Result<Self> {
        ctx.extensions.get().ok_or_else(|| {
            ToolError::Internal(format!("missing call context: {}", type_name::<T>()))
        })
    }
}
