use std::sync::Arc;

use futures::future::BoxFuture;
use pixy_mcp::abort::AbortSignal;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpSelectItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

impl McpSelectItem {
    pub fn new(
        value: impl Into<String>,
        label: impl Into<String>,
        description: Option<String>,
    ) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpMenu {
    pub title: String,
    pub details: Option<String>,
    pub error: Option<String>,
    pub items: Vec<McpSelectItem>,
    pub empty: Option<String>,
    pub selected: Option<String>,
    pub confirm_label: String,
    pub cancel_label: String,
}

pub type MenuBuilder = Arc<dyn Fn() -> McpMenu + Send + Sync>;
pub type Unsubscribe = Box<dyn FnOnce() + Send + Sync>;
pub type Subscribe = Arc<dyn Fn(Arc<dyn Fn() + Send + Sync>) -> Unsubscribe + Send + Sync>;

pub trait McpUi: Send + Sync {
    fn menu(
        &self,
        build: MenuBuilder,
        subscribe: Option<Subscribe>,
    ) -> BoxFuture<'static, Option<String>>;

    fn status(&self, title: &str, message: &str, on_cancel: Option<Arc<dyn Fn() + Send + Sync>>);

    fn redirect_url(
        &self,
        title: &str,
        authorization_url: &str,
        signal: AbortSignal,
    ) -> BoxFuture<'static, Option<String>>;
}

pub type ManageFn = Box<dyn FnOnce(Arc<dyn McpUi>) -> BoxFuture<'static, ()> + Send>;

pub trait McpManagerHost: Send + Sync {
    fn show(&self, manage: ManageFn) -> BoxFuture<'static, Result<(), String>>;
}
