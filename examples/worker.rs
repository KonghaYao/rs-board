//! Run one word-count task with `cargo run --example worker -- word-count`.
//! Set BOARD_URL and BOARD_TOKEN for a remote board. A local server can use
//! its saved credential. Use distinct BOARD_PROFILE values for parallel workers.
use rs_board::{ClaimOptions, Client};
use std::time::Duration;

const LEASE: Duration = Duration::from_secs(90);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let channel = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "word-count".into());
    let client = Client::from_env().await?;
    let options = ClaimOptions::default()
        .lease(LEASE)
        .wait(Duration::from_secs(5));
    let Some(mut claim) = client.claim_ready_with(&channel, options).await? else {
        println!("No ready task in {channel}");
        return Ok(());
    };
    let id = claim.id().to_owned();

    // Pin this future once so a renewal never restarts the work.
    let job = client.thread(&id);
    tokio::pin!(job);
    let thread = loop {
        tokio::select! {
            result = &mut job => match result {
                Ok(thread) => break thread,
                Err(error) => {
                    claim.release().await?;
                    return Err(error.into());
                }
            },
            _ = tokio::time::sleep(LEASE / 3) => {
                // Stop on loss of the lease instead of reporting stale work.
                claim.renew(LEASE).await?;
            }
            _ = tokio::signal::ctrl_c() => {
                claim.release().await?;
                return Ok(());
            }
        }
    };
    let count: usize = std::iter::once(&thread.message)
        .chain(&thread.replies)
        .filter(|message| !message.deleted)
        .map(|message| message.text.split_whitespace().count())
        .sum();
    claim.complete(&format!("{count} words")).await?;
    println!("Completed task #{id} with {count} words");
    Ok(())
}
