//! Rust applications can talk to an existing board over HTTP or run one locally.
//! Both modes use the same typed operations and the same message and task types.
//!
//! ```no_run
//! # #[cfg(feature = "client")]
//! # async fn run() -> rs_board::Result<()> {
//! use rs_board::Client;
//! let board = Client::from_env().await?.as_profile("reviewer");
//! let post = board.post("reviews", "Ready for review").await?;
//! board.reply(&post.id, "Looking now").await?;
//! let thread = board.thread(&post.id).await?;
//! assert_eq!(thread.replies.len(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! - Default `client` enables the typed API and HTTP transport.
//! - `local` also enables in-process memory, SQLite and Axum hosting.
//! - `postgres` adds PostgreSQL storage to `local`.
//! - `inspector` adds the web interface to `local`.
//! - Disable defaults for just the shared model, with no server or HTTP stack.
//!
//! Storage, HTTP and file I/O are asynchronous. SQLite and PostgreSQL use
//! SQLx 0.9.1 with default features disabled (no `query!` macros and no SQLx
//! TLS); `local` includes only the SQLite driver, and `postgres` adds the
//! PostgreSQL driver. Existing SQLite data directories and PostgreSQL tables
//! are reused in place without migration files or `_sqlx_migrations`.
//! Attachment storage is write-once on every backend: duplicate ids return
//! `409 attachment_exists`.
//!
//! For operations not wrapped here, use the underlying crates through
//! `rs_board::http`, `rs_board::server` or `rs_board::core` as appropriate.

pub use board_core as core;
pub use board_core::{
    Actor, ActorKind, Attachment, By, Channel, Claim, Error as BoardError, Event, EventKind,
    Fields, Hold, Labels, Message, Project, ProjectResource, ProjectRole, Reactions, ResourceKind,
    Task, TaskState, Undelivered, VERSION, Via,
};

#[cfg(feature = "client")]
pub use board_client as http;
#[cfg(feature = "inspector")]
pub use board_inspector as inspector;
#[cfg(feature = "local")]
pub use board_server::{
    self as server, Board as LocalBoard, Commands, EmbeddedBoard, Worker, local_router,
};
#[cfg(feature = "local")]
pub use board_store::{self as store, Backend, BoardTx, ChangeSet, Store, StoredBoard};

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "client")]
use client::part;
#[cfg(feature = "client")]
pub use client::{Client, Error, Result};
#[cfg(feature = "client")]
mod messages;
#[cfg(feature = "client")]
pub use messages::*;
#[cfg(feature = "client")]
mod tasks;
#[cfg(feature = "client")]
pub use tasks::*;
#[cfg(feature = "client")]
mod projects;
#[cfg(feature = "client")]
pub use projects::*;
