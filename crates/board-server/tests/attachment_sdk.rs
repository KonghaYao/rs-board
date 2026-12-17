//! Exercise binary transfers directly against Board, without a listener or a token.
use board_core::{Attachment, By, Request};
use board_server::Board;
use serde_json::json;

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
