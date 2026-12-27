//! Exercise binary transfers directly against Board, without a listener or a token.
mod support;
use board_core::{Attachment, By, Request};
use board_server::{Board, EmbeddedBoard};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn typed_attachments_survive_reopening_and_keep_their_wire_shape() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let board = Board::open_sqlite(dir.path()).await?;
    let by = By::new("local:user:ada", Some("build"));
    let bytes = vec![0, 1, 127, 128, 255];
    let file: Attachment = board
        .upload(
            &by,
            "tmp/dir\\ 记录%2F.bin\n",
            "Application/OCTET-Stream; version=1",
            bytes.clone(),
        )
        .await?;
    assert_eq!(file.name, "记录%2F.bin");
    assert_eq!(file.media_type, "application/octet-stream");
    assert_eq!(file.size, bytes.len() as u64);
    assert_eq!(file.id.len(), 22);
    assert!(!file.id.starts_with('-'));
    drop(board);

    let board = Board::open_sqlite(dir.path()).await?;
    let path = format!("/attachments/{}", file.id);
    let meta = board.request(Request::new("GET", &path)).await?;
    assert_eq!(
        meta,
        json!({"id":file.id,"name":"记录%2F.bin","type":"application/octet-stream","size":5})
    );
    assert_eq!(board.download(&by, &file.id).await?, bytes);
    let wrong_id = format!("{}?other", file.id);
    assert_eq!(
        board.download(&by, &wrong_id).await.unwrap_err().code,
        "attachment_not_found"
    );
    Ok(())
}

#[tokio::test]
async fn upload_permissions_and_channel_visibility_apply_to_typed_reads() -> anyhow::Result<()> {
    let board = Board::memory();
    for (user, permissions) in [("writer", "post"), ("reader", "read"), ("syncer", "sync")] {
        board
            .request(Request::new("POST", "/grants").with_body(json!({
                "principals":[{"kind":"user","userId":user}],
                "can":{"*":[],"docs":[permissions]}
            })))
            .await?;
    }
    let writer = By::new("local:user:writer", Some("build"));
    let reader = By::new("local:user:reader", None);
    let syncer = By::new("local:user:syncer", None);
    let denied = board
        .upload(&reader, "note", "text/plain", vec![1])
        .await
        .unwrap_err();
    assert_eq!((denied.status, denied.code.as_str()), (403, "forbidden"));
    board
        .upload(&syncer, "archive", "text/plain", vec![2])
        .await?;
    let file = board.upload(&writer, "note", "text/plain", vec![3]).await?;
    let same_user = By::new(&writer.principal, Some("review"));
    assert_eq!(board.download(&same_user, &file.id).await?, [3]);
    let hidden = board.download(&reader, &file.id).await.unwrap_err();
    assert_eq!(
        (hidden.status, hidden.code.as_str()),
        (404, "attachment_not_found")
    );
    assert_eq!(
        hidden,
        board.download(&reader, "missing").await.unwrap_err()
    );

    let message = board
        .request(
            Request::new("POST", "/messages")
                .as_user(&writer.principal, writer.profile.as_deref())
                .with_body(json!({"channel":"docs","text":"notes","attachments":[file.id]})),
        )
        .await?;
    assert_eq!(message["message"]["attachments"][0], json!(file));
    assert_eq!(board.download(&reader, &file.id).await?, [3]);
    Ok(())
}

#[tokio::test]
async fn upload_rejects_unsafe_names_and_enforces_the_size_boundary() -> anyhow::Result<()> {
    let board = Board::memory();
    let by = By::new("local:user:ada", None);
    const LIMIT: usize = 4 * 1024 * 1024;
    for (name, len, status, code) in [
        ("empty", 0, 400, "bad_request"),
        ("too-large", LIMIT + 1, 413, "too_large"),
        ("tmp/.hidden", 1, 400, "invalid_attachment"),
        ("file\u{202e}txt", 1, 400, "invalid_attachment"),
    ] {
        let err = board
            .upload(&by, name, "text/plain", vec![0; len])
            .await
            .unwrap_err();
        assert_eq!((err.status, err.code.as_str()), (status, code));
    }
    let max = board.upload(&by, "", "text/plain", vec![0; LIMIT]).await?;
    assert_eq!(max.name, "file");
    assert_eq!(max.size, LIMIT as u64);
    Ok(())
}

async fn open_embedded(
    config: support::Config,
) -> anyhow::Result<(
    tempfile::TempDir,
    support::SqliteBackend,
    EmbeddedBoard<support::SqliteBackend>,
)> {
    let dir = tempfile::tempdir()?;
    let backend = support::SqliteBackend::open(dir.path(), config).await?;
    let probe = backend.clone();
    Ok((dir, probe, EmbeddedBoard::new(backend)))
}

#[tokio::test]
async fn upload_permission_failure_writes_no_attachment_bytes() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    board
        .request(Request::new("POST", "/grants").with_body(json!({
            "principals":[{"kind":"user","userId":"reader"}],
            "can":{"*":[],"docs":["read"]}
        })))
        .await?;
    let reader = By::new("local:user:reader", None);
    let error = board
        .upload(&reader, "note", "text/plain", vec![1])
        .await
        .unwrap_err();
    assert_eq!((error.status, error.code.as_str()), (403, "forbidden"));
    assert_eq!(probe.puts(), 0);
    assert!(probe.stored().is_empty());
    Ok(())
}

#[tokio::test]
async fn upload_write_failure_leaves_no_attachment_metadata() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config {
        fail_put: true,
        ..Default::default()
    })
    .await?;
    let board = embedded.local();
    let by = By::new("local:user:ada", None);
    let error = board
        .upload(&by, "note", "text/plain", vec![7])
        .await
        .unwrap_err();
    assert_eq!(
        (error.status, error.code.as_str()),
        (507, "insufficient_storage")
    );
    assert_eq!(probe.puts(), 1);
    assert!(probe.stored().is_empty());
    assert!(probe.state().await.attachments.is_empty());
    Ok(())
}

#[tokio::test]
async fn download_without_permission_does_not_read_attachment_bytes() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    for (user, permissions) in [("writer", "post"), ("reader", "read"), ("syncer", "sync")] {
        board
            .request(Request::new("POST", "/grants").with_body(json!({
                "principals":[{"kind":"user","userId":user}],
                "can":{"*":[],"docs":[permissions]}
            })))
            .await?;
    }
    let writer = By::new("local:user:writer", Some("build"));
    let file = board.upload(&writer, "note", "text/plain", vec![3]).await?;
    assert_eq!(probe.puts(), 1);
    assert_eq!(probe.gets(), 0);
    let reader = By::new("local:user:reader", None);
    let hidden = board.download(&reader, &file.id).await.unwrap_err();
    assert_eq!(
        (hidden.status, hidden.code.as_str()),
        (404, "attachment_not_found")
    );
    assert_eq!(probe.gets(), 0);
    assert_eq!(board.download(&writer, &file.id).await?, vec![3]);
    assert_eq!(probe.gets(), 1);
    Ok(())
}

#[tokio::test]
async fn download_reads_bytes_after_metadata_transaction_releases_locks() -> anyhow::Result<()> {
    let gate = support::Gate::new();
    let (_dir, probe, embedded) = open_embedded(support::Config {
        gate_get: Some(gate.clone()),
        ..Default::default()
    })
    .await?;
    let board = embedded.local();
    let by = By::new("local:user:ada", None);
    let data = vec![9, 8, 7];
    let file = board
        .upload(&by, "note", "text/plain", data.clone())
        .await?;
    assert_eq!(probe.gets(), 0);
    let downloader = board.clone();
    let id = file.id.clone();
    let by_clone = by.clone();
    let pending = tokio::spawn(async move { downloader.download(&by_clone, &id).await });
    gate.wait_arrived().await;
    let post = tokio::time::timeout(
        Duration::from_secs(1),
        board.post("dev", "while download bytes read"),
    )
    .await??;
    assert_eq!(post["text"], "while download bytes read");
    let tx = tokio::time::timeout(Duration::from_secs(1), embedded.begin()).await??;
    tx.rollback().await;
    assert_eq!(probe.gets(), 1);
    gate.open();
    let bytes = tokio::time::timeout(Duration::from_secs(5), pending).await???;
    assert_eq!(bytes, data);
    Ok(())
}

#[tokio::test]
async fn multiple_attachments_keep_order_and_metadata() -> anyhow::Result<()> {
    let board = Board::memory();
    let by = By::new("local:user:ada", None);
    let first = board
        .upload(&by, "first.txt", "text/plain", b"one".to_vec())
        .await?;
    let second = board
        .upload(
            &by,
            "second.bin",
            "Application/Octet-Stream",
            vec![2, 3, 4, 5],
        )
        .await?;
    let response = board
        .request(
            Request::new("POST", "/messages")
                .as_user(&by.principal, by.profile.as_deref())
                .with_body(json!({
                    "channel":"docs",
                    "text":"two files",
                    "attachments":[first.id.clone(), second.id.clone()]
                })),
        )
        .await?;
    assert_eq!(response["message"]["attachments"][0], json!(first));
    assert_eq!(response["message"]["attachments"][1], json!(second));
    assert_eq!(board.download(&by, &first.id).await?, b"one");
    assert_eq!(board.download(&by, &second.id).await?, vec![2, 3, 4, 5]);
    let missing = board.download(&by, "missing").await.unwrap_err();
    assert_eq!(
        (missing.status, missing.code.as_str()),
        (404, "attachment_not_found")
    );
    Ok(())
}
