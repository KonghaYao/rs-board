//! Run on a single application thread to exercise the async storage APIs.
mod support;
use board_core::Request;
use board_server::{Board, EmbeddedBoard};
use board_store::Store;
use serde_json::json;
use std::time::Duration;
#[cfg(any(feature = "postgres", feature = "inspector"))]
use tokio::net::TcpListener;
use tokio::time::timeout;

#[tokio::test]
async fn open_sqlite_persists_messages_across_handles() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let message = {
        let board = Board::open_sqlite(data.path()).await?;
        let worker = board.start_background();
        let message = board.post("demo", "embedded").await?;
        worker.shutdown().await?;
        message
    };
    let reopened = Board::open_sqlite(data.path().to_owned()).await?;
    let thread = reopened.thread(message["id"].as_str().unwrap()).await?;
    assert_eq!(thread["message"], message);
    Ok(())
}

#[tokio::test]
async fn concurrent_sqlite_open_and_host_task_progress() -> anyhow::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let data = tempfile::tempdir()?;
    let progress = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let ticker = tokio::spawn({
        let progress = progress.clone();
        let stop = stop.clone();
        async move {
            while !stop.load(Ordering::SeqCst) {
                progress.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }
    });
    let opened = timeout(Duration::from_secs(5), async {
        let (a, b) = tokio::join!(
            Board::open_sqlite(data.path()),
            Board::open_sqlite(data.path())
        );
        let (a, b) = (a?, b?);
        while progress.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
        Ok::<_, board_core::Error>((a, b))
    })
    .await??;
    stop.store(true, Ordering::SeqCst);
    ticker.abort();
    let (a, b) = opened;
    let message = a.post("demo", "runtime stayed free").await?;
    assert_eq!(
        b.thread(message["id"].as_str().unwrap()).await?["message"],
        message
    );
    Ok(())
}

#[cfg(not(feature = "postgres"))]
#[tokio::test]
async fn disabled_postgres_never_falls_back_to_local_storage() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let options = board_server::Options {
        port: 0,
        open: false,
        dir: dir.path().to_owned(),
        database_url: Some("postgres://localhost/test".into()),
        ..Default::default()
    };
    let err = timeout(Duration::from_secs(5), board_server::serve(options))
        .await?
        .unwrap_err();
    assert!(err.to_string().contains("postgres feature"));
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_startup_yields_to_the_host_runtime() -> anyhow::Result<()> {
    // The peer must run on the same current-thread executor while the database client's
    // synchronous protocol exchange waits for a response.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!(
        "postgres://embed@127.0.0.1:{}/embed?sslmode=disable",
        listener.local_addr()?.port()
    );
    let peer = async {
        let (socket, _) = listener.accept().await.unwrap();
        drop(socket);
    };
    let (connected, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(Board::open_postgres(url), peer)
    })
    .await?;
    let err = connected
        .err()
        .expect("the mock peer closed during startup");
    assert_eq!(err.code, "no_store");
    Ok(())
}

#[tokio::test]
async fn worker_fires_scheduled_messages_without_a_polling_client() -> anyhow::Result<()> {
    let store = Store::memory();
    let board = Board::new(store.clone());
    board
        .request(Request::new("POST", "/schedules").with_body(json!({
            "channel":"later", "in":"0s", "text":"time to ship"
        })))
        .await?;
    // Read the raw in-memory projection. A Board request would tick the
    // scheduler itself, allowing a test with no worker to pass.
    assert!(store.transaction(|s| Ok(s.messages.is_empty())).await?);
    let worker = board.start_background();
    timeout(Duration::from_secs(5), async {
        while store
            .transaction(|s| Ok(s.messages.is_empty()))
            .await
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    worker.shutdown().await?;
    store
        .transaction(|state| {
            assert_eq!(state.messages.len(), 1);
            assert_eq!(state.messages.values().next().unwrap().text, "time to ship");
            Ok(())
        })
        .await?;
    Ok(())
}

#[cfg(feature = "inspector")]
#[tokio::test]
async fn host_api_and_inspector_can_share_one_listener() -> anyhow::Result<()> {
    use axum::{Router, http::Method, routing::get};
    use board_client::Board as Http;
    use tokio::sync::oneshot;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let url = format!("{origin}/api/board");
    let board = Board::memory();
    let worker = board.start_background();
    let (api, token) = board_server::local_router(board.clone(), &url, "host");
    let inspector = board_inspector::routes(url.clone(), Some(token.clone()), "/ui".into(), None);
    let host = Router::new()
        .route("/health", get(|| async { "up" }))
        .fallback(|| async { "host" })
        .merge(api)
        .merge(inspector);
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, host)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    let browser = Http::new(&origin, None)?;
    for (path, expected) in [("/health", "up"), ("/other", "host")] {
        assert_eq!(
            browser
                .request(Method::GET, path)
                .send()
                .await?
                .text()
                .await?,
            expected
        );
    }
    let api = Http::new(&url, Some(token.clone()))?;
    let post = api.post("dev", "shared message").await?;
    let id = post["id"].as_str().unwrap();
    board.reply(id, "in-process reply").await?;
    let html = browser
        .request(Method::GET, &format!("/ui/activity?thread={id}"))
        .header("cookie", "board-profile=dmlzaXRvcg")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(html.contains("shared message"));
    assert!(html.contains("in-process reply"));
    assert!(!html.contains(&token));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), server).await???;
    worker.shutdown().await?;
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
async fn embedded_guard_commits_host_sql_and_commands_together() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    let mut tx = embedded.begin().await?;
    let out = tx.commands(|commands| commands.execute(&support::message("dev", "from guard")))?;
    let id = out["message"]["id"].as_str().unwrap().to_owned();
    sqlx::query("INSERT INTO host_items (id,value) VALUES (?1,?2)")
        .bind("row1")
        .bind("one")
        .execute(tx.host())
        .await?;
    assert!(
        timeout(Duration::from_millis(50), embedded.begin())
            .await
            .is_err()
    );
    assert!(probe.host_rows().await.is_empty());
    assert_eq!(probe.event_count().await, 0);
    tx.commit().await?;
    assert_eq!(
        probe.host_rows().await,
        vec![("row1".to_string(), "one".to_string())]
    );
    let count = probe.event_count().await;
    assert!(count > 0);
    assert_eq!(probe.revision().await, 1);
    assert_eq!(board.thread(&id).await?["message"]["text"], "from guard");
    let mut tx = embedded.begin().await?;
    let events =
        tx.commands(|commands| commands.execute(&Request::new("GET", "/events?after=0")))?;
    tx.commit().await?;
    assert_eq!(events["cursor"], count.to_string());
    let rows = events["events"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() as i64 <= count);
    assert!(
        rows.iter()
            .any(|row| row["message"]["text"] == "from guard")
    );
    Ok(())
}

#[tokio::test]
async fn embedded_guard_drop_rolls_back_both_sides() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    {
        let mut tx = embedded.begin().await?;
        tx.commands(|commands| commands.execute(&support::message("dev", "dropped")))?;
        sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','one')")
            .execute(tx.host())
            .await?;
        assert!(probe.host_rows().await.is_empty());
    }
    assert_eq!(probe.revision().await, 0);
    assert_eq!(probe.event_count().await, 0);
    assert!(probe.host_rows().await.is_empty());
    let events = board
        .request(Request::new("GET", "/events?after=0"))
        .await?;
    assert_eq!(events["cursor"], "0");
    let mut tx = embedded.begin().await?;
    let out = tx.commands(|commands| commands.execute(&support::message("dev", "kept")))?;
    let id = out["message"]["id"].as_str().unwrap().to_owned();
    sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','two')")
        .execute(tx.host())
        .await?;
    tx.commit().await?;
    assert_eq!(
        probe.host_rows().await,
        vec![("row1".to_string(), "two".to_string())]
    );
    let count = probe.event_count().await;
    assert!(count > 0);
    let events = board
        .request(Request::new("GET", "/events?after=0"))
        .await?;
    assert_eq!(events["cursor"], count.to_string());
    let rows = events["events"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() as i64 <= count);
    assert!(rows.iter().any(|row| row["message"]["text"] == "kept"));
    assert_eq!(board.thread(&id).await?["message"]["text"], "kept");
    Ok(())
}

#[tokio::test]
async fn embedded_guard_command_failure_poisons_commit() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    let mut tx = embedded.begin().await?;
    sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','one')")
        .execute(tx.host())
        .await?;
    let bad = Request::new("POST", "/messages").with_body(json!({}));
    let error = tx.commands(|commands| commands.execute(&bad)).unwrap_err();
    assert_eq!(error.status, 400);
    let retry = tx
        .commands(|commands| commands.execute(&support::message("dev", "never")))
        .unwrap_err();
    assert_eq!(retry, error);
    let commit = tx.commit().await.unwrap_err();
    assert_eq!(commit, error);
    assert!(probe.host_rows().await.is_empty());
    assert_eq!(probe.event_count().await, 0);
    assert_eq!(probe.revision().await, 0);
    let events = board
        .request(Request::new("GET", "/events?after=0"))
        .await?;
    assert_eq!(events["cursor"], "0");
    Ok(())
}

#[tokio::test]
async fn embedded_guard_panic_rolls_back_and_preserves_payload() -> anyhow::Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    let mut tx = embedded.begin().await?;
    sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','one')")
        .execute(tx.host())
        .await?;
    let payload = catch_unwind(AssertUnwindSafe(|| {
        tx.commands(|commands| -> board_core::Result<serde_json::Value> {
            commands.execute(&support::message("dev", "before panic"))?;
            panic!("host callback panic payload");
        })
    }));
    let payload = match payload {
        Err(payload) => payload,
        Ok(_) => panic!("expected the host callback panic"),
    };
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"host callback panic payload")
    );
    let error = tx.commit().await.unwrap_err();
    assert_eq!((error.status, error.code.as_str()), (500, "no_store"));
    assert!(probe.host_rows().await.is_empty());
    assert_eq!(probe.event_count().await, 0);
    let events = board
        .request(Request::new("GET", "/events?after=0"))
        .await?;
    assert_eq!(events["cursor"], "0");
    Ok(())
}

#[tokio::test]
async fn embedded_guard_host_sql_error_rolls_back_with_drop() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let mut tx = embedded.begin().await?;
    tx.commands(|commands| commands.execute(&support::message("dev", "host error")))?;
    sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','one')")
        .execute(tx.host())
        .await?;
    let duplicate = sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','two')")
        .execute(tx.host())
        .await;
    assert!(duplicate.is_err());
    drop(tx);
    assert!(probe.host_rows().await.is_empty());
    assert_eq!(probe.event_count().await, 0);
    assert_eq!(probe.revision().await, 0);
    let mut next = timeout(Duration::from_secs(5), embedded.begin()).await??;
    let events =
        next.commands(|commands| commands.execute(&Request::new("GET", "/events?after=0")))?;
    next.rollback().await;
    assert_eq!(events["cursor"], "0");
    Ok(())
}

#[tokio::test]
async fn embedded_guard_cancel_rolls_back_pending_future() -> anyhow::Result<()> {
    let (_dir, probe, embedded) = open_embedded(support::Config::default()).await?;
    let board = embedded.local();
    let task_embedded = embedded.clone();
    let (ready, started) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut tx = task_embedded.begin().await?;
        tx.commands(|commands| commands.execute(&support::message("dev", "canceled")))?;
        sqlx::query("INSERT INTO host_items (id,value) VALUES ('row1','one')")
            .execute(tx.host())
            .await
            .map_err(|e| board_core::Error::new(500, "no_store", e.to_string()))?;
        let _ = ready.send(());
        std::future::pending::<board_core::Result<()>>().await
    });
    started.await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(probe.event_count().await, 0);
    assert!(probe.host_rows().await.is_empty());
    assert_eq!(probe.revision().await, 0);
    let mut tx = timeout(Duration::from_secs(5), embedded.begin()).await??;
    let events =
        tx.commands(|commands| commands.execute(&Request::new("GET", "/events?after=0")))?;
    tx.rollback().await;
    assert_eq!(events["cursor"], "0");
    let events = board
        .request(Request::new("GET", "/events?after=0"))
        .await?;
    assert_eq!(events["cursor"], "0");
    Ok(())
}

#[tokio::test]
async fn embedded_guard_can_commit_while_local_provider_request_is_suspended() -> anyhow::Result<()>
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let gate = support::Gate::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = format!("http://{}", listener.local_addr()?);
    let provider_gate = gate.clone();
    let provider = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = socket.read(&mut buf).await.unwrap();
        provider_gate.hold().await;
        let body = r#"{"ok":true,"channels":[{"name":"team","id":"C1"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let mut initial = board_core::State::default();
    initial.extra.providers = json!({
        "work":{"platform":"slack","token":"testing","api":api}
    });
    let (_dir, _probe, embedded) = open_embedded(support::Config {
        initial: Some(initial),
        ..Default::default()
    })
    .await?;
    let board = embedded.local();
    board
        .request(Request::new("POST", "/inbox/work").with_body(json!({"events":[
            {"id":"n1","event":{"kind":"message","channel":"work:C1","thread":"work:C1:1","subthread":null,"message":"1","text":"hi","author":{}}}
        ]})))
        .await?;
    let reader = board.clone();
    let pending = tokio::spawn(async move {
        reader
            .request(Request::new("GET", "/inbox/work?channel=%23team"))
            .await
    });
    gate.wait_arrived().await;
    let mut tx = timeout(Duration::from_secs(1), embedded.begin()).await??;
    let out =
        tx.commands(|commands| commands.execute(&support::message("dev", "during provider")))?;
    let id = out["message"]["id"].as_str().unwrap().to_owned();
    timeout(Duration::from_secs(1), tx.commit()).await??;
    assert_eq!(
        board.thread(&id).await?["message"]["text"],
        "during provider"
    );
    gate.open();
    let history = timeout(Duration::from_secs(5), pending).await???;
    assert_eq!(history["events"][0]["channel"], "work:C1");
    timeout(Duration::from_secs(5), provider).await??;
    Ok(())
}
