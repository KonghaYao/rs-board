//! Local Board tools over an MCP stdio connection. The launcher chooses the
//! database and identity once. No tool accepts a URL, directory or credentials.
mod tools;

use anyhow::Result;
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer},
};
use rs_board::{Client, LocalBoard};
use serde_json::{Value, json};
use std::path::Path;
use std::{
    future::Future,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{Semaphore, watch};

// rmcp drains responses on EOF. End idle waits before drain, while leaving
// in-flight writes to finish under the ordinary Board transaction rules.
struct Input<R>(R, watch::Sender<bool>);
impl<R: AsyncRead + Unpin> AsyncRead for Input<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let capacity = buf.remaining();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if result.is_ready() && capacity != 0 && buf.filled().len() == before {
            self.1.send_replace(true);
        }
        result
    }
}

struct BoardMcp {
    client: Client,
    catalog: Vec<Tool>,
    calls: Semaphore,
    waits: Semaphore,
    eof: watch::Receiver<bool>,
}

impl BoardMcp {
    fn new(client: Client, catalog: Vec<Tool>, eof: watch::Receiver<bool>) -> Self {
        Self {
            client,
            catalog,
            calls: Semaphore::new(32),
            waits: Semaphore::new(8),
            eof,
        }
    }

    /// Run one validated tool call. Cancelling or closing the input of a long
    /// poll releases its semaphore slot; other calls finish normally.
    async fn dispatch(
        &self,
        name: &str,
        args: Value,
        cancel: impl Future<Output = ()>,
        mut eof: watch::Receiver<bool>,
    ) -> CallToolResponse {
        // A backlog of long polls must leave room for renewals and settlement.
        let slots = if matches!(name, "events" | "wait") {
            &self.waits
        } else {
            &self.calls
        };
        let Ok(_permit) = slots.try_acquire() else {
            return CallToolResponse::Complete(CallToolResult::structured_error(
                json!({"code":"busy","message":"too many concurrent Board calls"}),
            ));
        };
        let call = tools::execute(&self.client, name, args);
        let response = if matches!(name, "events" | "wait") {
            tokio::select! {
                value = call => value,
                _ = cancel => Err(json!({"code":"cancelled","message":"poll cancelled"})),
                _ = eof.wait_for(|v| *v) => Err(json!({"code":"closed","message":"input closed"})),
            }
        } else {
            call.await
        };
        let result = match response {
            Ok(value) => CallToolResult::structured(value),
            Err(value) => CallToolResult::structured_error(value),
        };
        CallToolResponse::Complete(result)
    }
}

impl ServerHandler for BoardMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("rs-board", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.catalog.clone()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.catalog.iter().find(|t| t.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.as_ref();
        if self.get_tool(name).is_none() {
            return Err(ErrorData::invalid_params("unknown Board tool", None));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        let args = match tools::parse(name, args) {
            Ok(args) => args,
            Err(error) => {
                return Ok(CallToolResponse::Complete(
                    CallToolResult::structured_error(error),
                ));
            }
        };
        Ok(self
            .dispatch(name, args, ctx.ct.cancelled(), self.eof.clone())
            .await)
    }
}

/// Serve a single host until stdin closes, without starting an HTTP listener.
pub async fn serve(dir: &Path, profile: Option<&str>) -> Result<()> {
    let profile = profile.map(rs_board::server::profile_name).transpose()?;
    let catalog = tools::list();
    let board = LocalBoard::open_sqlite(dir).await?;
    let principal = format!("local:user:{}", rs_board::server::local_handle());
    let (closed, eof) = watch::channel(false);
    let service = BoardMcp::new(
        Client::local_as(board.clone(), &principal, profile.as_deref()),
        catalog,
        eof,
    );
    let (stdin, stdout) = rmcp::transport::io::stdio_pipes();
    let running = service.serve((Input(stdin, closed), stdout)).await?;
    let worker = board.start_background();
    let result = running.waiting().await;
    worker.shutdown().await?;
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structured(response: CallToolResponse) -> Value {
        match response {
            CallToolResponse::Complete(result) => result.structured_content.unwrap_or(Value::Null),
            _ => panic!("expected a complete tool response"),
        }
    }

    #[tokio::test]
    async fn cancelled_long_poll_releases_wait_slot_and_leaves_board_writable() {
        let (_eof_tx, eof) = watch::channel(false);
        let mcp = BoardMcp::new(Client::memory(), Vec::new(), eof);
        let cancel = async { tokio::task::yield_now().await };
        let value = structured(
            mcp.dispatch(
                "wait",
                json!({"after":"0","waitMs":30000}),
                cancel,
                mcp.eof.clone(),
            )
            .await,
        );
        assert_eq!(value["code"], "cancelled");
        assert_eq!(mcp.waits.available_permits(), 8);
        assert_eq!(mcp.calls.available_permits(), 32);

        let posted = structured(
            mcp.dispatch(
                "post",
                json!({"channel":"work","text":"ok"}),
                std::future::pending(),
                mcp.eof.clone(),
            )
            .await,
        );
        assert_eq!(posted["message"]["text"], "ok");
        assert_eq!(mcp.calls.available_permits(), 32);
    }

    #[tokio::test]
    async fn closed_input_releases_long_poll_slot() {
        let (closed, eof) = watch::channel(false);
        closed.send_replace(true);
        let mcp = BoardMcp::new(Client::memory(), Vec::new(), eof);
        let value = structured(
            mcp.dispatch(
                "events",
                json!({"after":"0","waitMs":30000}),
                std::future::pending(),
                mcp.eof.clone(),
            )
            .await,
        );
        assert_eq!(value["code"], "closed");
        assert_eq!(mcp.waits.available_permits(), 8);
    }

    #[tokio::test]
    async fn busy_long_poll_slot_reports_busy_without_blocking_other_calls() {
        let (_eof_tx, eof) = watch::channel(false);
        let mcp = BoardMcp::new(Client::memory(), Vec::new(), eof);
        let held: Vec<_> = (0..8).map(|_| mcp.waits.try_acquire().unwrap()).collect();
        let busy = structured(
            mcp.dispatch(
                "wait",
                json!({"after":"0","waitMs":30000}),
                std::future::pending(),
                mcp.eof.clone(),
            )
            .await,
        );
        assert_eq!(busy["code"], "busy");
        assert_eq!(mcp.waits.available_permits(), 0);
        drop(held);
        assert_eq!(mcp.waits.available_permits(), 8);

        let cancel = async { tokio::task::yield_now().await };
        let cancelled = structured(
            mcp.dispatch(
                "wait",
                json!({"after":"0","waitMs":30000}),
                cancel,
                mcp.eof.clone(),
            )
            .await,
        );
        assert_eq!(cancelled["code"], "cancelled");
        assert_eq!(mcp.waits.available_permits(), 8);
    }
}
