//! Local Board tools over an MCP stdio connection. The launcher chooses the
//! database and identity once. No tool accepts a URL, directory or credentials.
mod tools;

use anyhow::{Context, Result};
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
        // A backlog of long polls must leave room for renewals and settlement.
        let slots = if matches!(name, "events" | "wait") {
            &self.waits
        } else {
            &self.calls
        };
        let Ok(_permit) = slots.try_acquire() else {
            return Ok(CallToolResponse::Complete(
                CallToolResult::structured_error(
                    json!({"code":"busy","message":"too many concurrent Board calls"}),
                ),
            ));
        };
        let args = Value::Object(request.arguments.unwrap_or_default());
        let call = tools::call(&self.client, name, args);
        let mut eof = self.eof.clone();
        let response = if matches!(name, "events" | "wait") {
            tokio::select! {
                value = call => value,
                _ = ctx.ct.cancelled() => Err(json!({"code":"cancelled","message":"poll cancelled"})),
                _ = eof.wait_for(|v| *v) => Err(json!({"code":"closed","message":"input closed"})),
            }
        } else {
            call.await
        };
        let result = match response {
            Ok(value) => CallToolResult::structured(value),
            Err(value) => CallToolResult::structured_error(value),
        };
        Ok(CallToolResponse::Complete(result))
    }
}

/// Serve a single host until stdin closes, without starting an HTTP listener.
pub async fn serve(dir: &Path, profile: Option<&str>) -> Result<()> {
    let profile = profile.map(rs_board::server::profile_name).transpose()?;
    let catalog = tools::list()
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<Tool>, _>>()
        .context("invalid Board tool schema")?;
    let board = LocalBoard::open_sqlite(dir).await?;
    let principal = format!("local:user:{}", rs_board::server::local_handle());
    let (closed, eof) = watch::channel(false);
    let service = BoardMcp {
        eof,
        client: Client::local_as(board.clone(), &principal, profile.as_deref()),
        catalog,
        calls: Semaphore::new(32),
        waits: Semaphore::new(8),
    };
    let (stdin, stdout) = rmcp::transport::io::stdio_pipes();
    let running = service.serve((Input(stdin, closed), stdout)).await?;
    let worker = board.start_background();
    let result = running.waiting().await;
    worker.shutdown().await?;
    result?;
    Ok(())
}
