//! Single-dataset server with a trusted local manifest. Defaults to Notes.
use anyhow::{Context, Result, ensure};
use sqlite_sync::{Schema, server::Server};
use std::{env, io::Write, net::SocketAddr};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [path, bind] = args.as_slice() else {
        anyhow::bail!("usage: SYNC_TOKEN=... syncd DATABASE 127.0.0.1:PORT");
    };
    let addr: SocketAddr = bind.parse()?;
    ensure!(
        addr.ip().is_loopback(),
        "serve on loopback and use a TLS proxy for remote clients"
    );
    let dataset = env::var("SYNC_DATASET").unwrap_or_else(|_| "notes".into());
    let token = env::var("SYNC_TOKEN").context("set SYNC_TOKEN")?;
    let schema = match env::var_os("SYNC_SCHEMA") {
        Some(file) => serde_json::from_reader(std::fs::File::open(file)?)?,
        None => Schema::notes(),
    };
    let server = Server::open(path, schema, &dataset, &token)?;
    let listener = TcpListener::bind(addr).await?;
    println!("http://{}", listener.local_addr()?);
    std::io::stdout().flush()?;
    axum::serve(listener, server.router()).await?;
    Ok(())
}
