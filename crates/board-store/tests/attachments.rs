use board_store::Store;

const INVALID: [&str; 9] = [
    "",
    ".",
    "..",
    "a/b",
    "a\\b",
    "/absolute",
    "../escape",
    "dir/../file",
    "nul\0byte",
];

#[tokio::test]
async fn memory_attachments_are_write_once_and_validate_ids() {
    let store = Store::memory();
    store.put("file-id_1.bin", b"first").await.unwrap();
    assert_eq!(store.get("file-id_1.bin").await.unwrap(), b"first");

    let duplicate = store.put("file-id_1.bin", b"second").await.unwrap_err();
    assert_eq!(duplicate.status, 409);
    assert_eq!(duplicate.code, "attachment_exists");
    assert_eq!(store.get("file-id_1.bin").await.unwrap(), b"first");

    let missing = store.get("missing").await.unwrap_err();
    assert_eq!(missing.status, 404);
    assert_eq!(missing.code, "attachment_not_found");

    for key in INVALID {
        let put = store.put(key, b"bad").await.unwrap_err();
        assert_eq!(
            (put.status, put.code.as_str()),
            (400, "invalid_attachment_id"),
            "put {key:?}"
        );
        let get = store.get(key).await.unwrap_err();
        assert_eq!(
            (get.status, get.code.as_str()),
            (400, "invalid_attachment_id"),
            "get {key:?}"
        );
    }
    assert_eq!(store.get("file-id_1.bin").await.unwrap(), b"first");
}

async fn attachment_files(store_dir: &std::path::Path) -> Vec<String> {
    let dir = store_dir.join("local/board/attachments");
    let mut out = Vec::new();
    let mut entries = tokio::fs::read_dir(&dir).await.unwrap();
    while let Some(entry) = entries.next_entry().await.unwrap() {
        out.push(entry.file_name().to_string_lossy().into_owned());
    }
    out.sort();
    out
}

#[tokio::test]
async fn sqlite_attachments_are_atomic_write_once_and_clean_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::sqlite(dir.path()).await.unwrap();
    let payload = vec![7_u8; 64 * 1024];

    store.put("file-id_1.bin", &payload).await.unwrap();
    assert_eq!(store.get("file-id_1.bin").await.unwrap(), payload);
    assert_eq!(attachment_files(dir.path()).await, vec!["file-id_1.bin"]);

    let duplicate = store
        .put("file-id_1.bin", b"replacement")
        .await
        .unwrap_err();
    assert_eq!(
        (duplicate.status, duplicate.code.as_str()),
        (409, "attachment_exists")
    );
    assert_eq!(store.get("file-id_1.bin").await.unwrap(), payload);
    assert_eq!(
        attachment_files(dir.path()).await,
        vec!["file-id_1.bin"],
        "duplicate put must not leave temp files"
    );

    // A directory at the final key makes publication fail after the temp file
    // was written; the temp file still must be removed.
    let blocked = dir.path().join("local/board/attachments/blocked");
    tokio::fs::create_dir(&blocked).await.unwrap();
    let failed = store.put("blocked", b"data").await.unwrap_err();
    assert_eq!(failed.code, "attachment_exists");
    assert_eq!(
        attachment_files(dir.path()).await,
        vec!["blocked", "file-id_1.bin"],
        "failed publish must not leave temp files"
    );
    tokio::fs::remove_dir(&blocked).await.unwrap();

    for key in INVALID {
        let err = store.put(key, b"bad").await.unwrap_err();
        assert_eq!(
            (err.status, err.code.as_str()),
            (400, "invalid_attachment_id")
        );
        let err = store.get(key).await.unwrap_err();
        assert_eq!(
            (err.status, err.code.as_str()),
            (400, "invalid_attachment_id")
        );
    }
    assert_eq!(attachment_files(dir.path()).await, vec!["file-id_1.bin"]);

    let missing = store.get("missing").await.unwrap_err();
    assert_eq!(
        (missing.status, missing.code.as_str()),
        (404, "attachment_not_found")
    );

    // A fresh store handle reads the committed file from disk.
    let reopened = Store::sqlite(dir.path()).await.unwrap();
    assert_eq!(reopened.get("file-id_1.bin").await.unwrap(), payload);
    assert!(reopened.put("another", b"ok").await.is_ok());
    assert_eq!(
        attachment_files(dir.path()).await,
        vec!["another", "file-id_1.bin"]
    );

    // Concurrent writers for one new key produce exactly one complete file.
    let (first, second) = tokio::join!(store.put("race", b"one"), store.put("race", b"two"));
    assert!(
        first.is_ok() ^ second.is_ok(),
        "exactly one writer must win"
    );
    let loser = first.err().or_else(|| second.err()).unwrap();
    assert_eq!(
        (loser.status, loser.code.as_str()),
        (409, "attachment_exists")
    );
    let stored = store.get("race").await.unwrap();
    assert!(stored == b"one" || stored == b"two");
    assert_eq!(
        attachment_files(dir.path()).await,
        vec!["another", "file-id_1.bin", "race"]
    );
}
