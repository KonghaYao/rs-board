#![cfg(feature = "postgres")]

use board_core::{Error, Result};
use board_store::Store;
use serde_json::json;
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

fn postgres_url() -> Option<String> {
    match std::env::var("BOARD_TEST_POSTGRES_URL") {
        Ok(url) if !url.is_empty() => Some(url),
        _ => {
            println!("skipped: BOARD_TEST_POSTGRES_URL is not set");
            None
        }
    }
}

fn unique_schema(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "board_t1_{prefix}_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn with_search_path(base: &str, schema: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}options[search_path]={schema}")
}

async fn admin_pool(base: &str) -> PgPool {
    let options = PgConnectOptions::from_str(base).unwrap();
    PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap()
}

async fn create_schema(admin: &PgPool, schema: &str) {
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA \"{schema}\"")))
        .execute(admin)
        .await
        .unwrap();
}

async fn drop_schema(admin: &PgPool, schema: &str) {
    sqlx::query(AssertSqlSafe(format!("DROP SCHEMA \"{schema}\" CASCADE")))
        .execute(admin)
        .await
        .unwrap();
}

async fn setup(base: &str, prefix: &str) -> (PgPool, String, String) {
    let schema = unique_schema(prefix);
    let admin = admin_pool(base).await;
    create_schema(&admin, &schema).await;
    let url = with_search_path(base, &schema);
    (admin, schema, url)
}

fn emit(state: &mut board_core::State) {
    state.emit("write", json!({}), None);
}

#[tokio::test]
async fn postgres_roundtrip_jsonb_bytea_and_cache_refresh() {
    let Some(base) = postgres_url() else {
        return;
    };
    let (admin, schema, url) = setup(&base, "roundtrip").await;
    let result = roundtrip_scenario(&admin, &schema, &url).await;
    drop_schema(&admin, &schema).await;
    admin.close().await;
    result.unwrap();
}

async fn roundtrip_scenario(admin: &PgPool, schema: &str, url: &str) -> Result<()> {
    let a = Store::postgres(url).await?;
    let b = Store::postgres(url).await?;

    let failed = a
        .transaction(|state| {
            emit(state);
            Err::<(), _>(Error::new(409, "conflict", "abort"))
        })
        .await
        .unwrap_err();
    assert_eq!(failed.code, "conflict");
    assert_eq!(a.transaction(|state| Ok(state.seq)).await?, 0);
    let revision: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT revision FROM \"{schema}\".board_state WHERE id=1"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(revision, 0);

    a.transaction(|state| {
        emit(state);
        Ok(state.seq)
    })
    .await?;
    assert!(a.cache_matches(|state| state.seq == 1).await?);
    let stored_seq: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT body->>'seq' FROM \"{schema}\".board_state WHERE id=1"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(stored_seq.as_deref(), Some("1"));
    let stored_cursor: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT body->>'cursor' FROM \"{schema}\".board_events WHERE seq=1"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(stored_cursor.as_deref(), Some("1"));

    // The second Store refreshes from the database and appends to the log.
    b.transaction(|state| {
        assert_eq!((state.seq, state.events.len()), (1, 1));
        emit(state);
        Ok(state.seq)
    })
    .await?;
    assert!(!a.cache_matches(|_| true).await?);
    a.transaction(|state| {
        assert_eq!((state.seq, state.events.len()), (2, 2));
        emit(state);
        Ok(())
    })
    .await?;
    assert!(a.cache_matches(|state| state.seq == 3).await?);

    let migrations: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='{schema}' AND table_name='_sqlx_migrations'"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(migrations, 0);

    // BYTEA attachments are write-once and survive a roundtrip.
    let payload = vec![0_u8, 1, 2, 127, 128, 255];
    a.put("file-1", &payload).await?;
    assert_eq!(a.get("file-1").await?, payload);
    let stored_len: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT octet_length(body)::int FROM \"{schema}\".board_files WHERE id='file-1'"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(stored_len as usize, payload.len());
    let duplicate = a.put("file-1", b"replacement").await.unwrap_err();
    assert_eq!(
        (duplicate.status, duplicate.code.as_str()),
        (409, "attachment_exists")
    );
    assert_eq!(a.get("file-1").await?, payload);
    let missing = a.get("missing").await.unwrap_err();
    assert_eq!(
        (missing.status, missing.code.as_str()),
        (404, "attachment_not_found")
    );
    let invalid = a.put("../escape", b"bad").await.unwrap_err();
    assert_eq!(
        (invalid.status, invalid.code.as_str()),
        (400, "invalid_attachment_id")
    );

    // Concurrent duplicate uploads still produce exactly one stored object.
    let (first, second) = tokio::join!(a.put("race", b"one"), a.put("race", b"two"));
    assert!(first.is_ok() ^ second.is_ok());
    match (first, second) {
        (Ok(()), Err(err)) | (Err(err), Ok(())) => {
            assert_eq!((err.status, err.code.as_str()), (409, "attachment_exists"));
        }
        _ => unreachable!(),
    }
    let raced = a.get("race").await?;
    assert!(raced == b"one" || raced == b"two");

    // Rollback leaves the revision and events untouched.
    let before: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT revision FROM \"{schema}\".board_state WHERE id=1"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    let failed = a
        .transaction(|state| {
            emit(state);
            Err::<(), _>(Error::new(409, "conflict", "abort"))
        })
        .await
        .unwrap_err();
    assert_eq!(failed.code, "conflict");
    let after: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT revision FROM \"{schema}\".board_state WHERE id=1"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(before, after);
    let events: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM \"{schema}\".board_events"
    )))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(events, 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_concurrent_first_open_and_two_store_writers() {
    let Some(base) = postgres_url() else {
        return;
    };
    let (admin, schema, url) = setup(&base, "concurrent").await;
    let result = concurrent_scenario(&schema, &url).await;
    drop_schema(&admin, &schema).await;
    admin.close().await;
    result.unwrap();
}

async fn concurrent_scenario(_schema: &str, url: &str) -> Result<()> {
    // Concurrent first opens all run schema initialization under the advisory lock.
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let url = url.to_owned();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            let store = Store::postgres(&url).await.unwrap();
            store
                .transaction(|state| {
                    emit(state);
                    Ok(())
                })
                .await
                .unwrap();
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    let check = Store::postgres(url).await.unwrap();
    check
        .transaction(|state| {
            assert_eq!((state.seq, state.events.len()), (8, 8));
            Ok(())
        })
        .await
        .unwrap();

    // Two Stores contend on the same board; FOR UPDATE + CAS must serialize
    // them without lost updates or duplicate sequences.
    let a = Store::postgres(url).await.unwrap();
    let b = Store::postgres(url).await.unwrap();
    let mut writers = Vec::new();
    for store in [a.clone(), b] {
        writers.push(tokio::spawn(async move {
            for _ in 0..15 {
                store
                    .transaction(|state| {
                        emit(state);
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
        }));
    }
    for writer in writers {
        writer.await.unwrap();
    }
    a.transaction(|state| {
        assert_eq!((state.seq, state.events.len()), (38, 38));
        assert!(state.events.iter().enumerate().all(|(index, event)| {
            event.cursor == (index + 1).to_string() && event.id == event.cursor
        }));
        Ok(())
    })
    .await
    .unwrap();
    assert!(a.cache_matches(|state| state.seq == 38).await?);

    Ok(())
}
