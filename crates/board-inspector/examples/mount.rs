//! A shared inspector in an Axum app. Point BOARD_URL and BOARD_TOKEN at the
//! board. Each visitor of the app chooses a profile before their first post.
use std::env;
use tokio::net::TcpListener;
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = env::var("INSPECT_PATH").unwrap_or_else(|_| "/board".into());
    let router = board_inspector::mount(
        env::var("BOARD_URL")?,
        env::var("BOARD_TOKEN").ok(),
        base.clone(),
        env::var("BOARD_PROFILE").ok(),
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    println!("http://{}{base}", listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}
