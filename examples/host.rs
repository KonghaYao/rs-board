//! Host the Board HTTP API, its web view and your own Axum routes on one listener.
//! Run with `cargo run -p rs-board --features inspector --example host`.
use axum::{Router, routing::get};
use rs_board::{Client, LocalBoard, inspector, local_router};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let url = format!("{origin}/api/board");
    let board = LocalBoard::memory();
    let worker = board.start_background();
    let local = Client::local(board.clone());
    local
        .post("welcome", "Shared with the host process")
        .await?;
    let (api, token) = local_router(board, &url, "host");
    let view = inspector::routes(url, Some(token), "/board".into(), None);
    let app = Router::new()
        .route("/health", get(|| async { "up" }))
        .merge(api)
        .merge(view);
    println!("Open {origin}/board/");
    // The host owns the runtime, listener and shutdown signal.
    tokio::select! {
        result = axum::serve(listener, app) => result?,
        signal = tokio::signal::ctrl_c() => signal?,
    }
    worker.shutdown().await?;
    Ok(())
}
