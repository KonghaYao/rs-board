//! Run on a single application thread to exercise the async storage APIs.
use board_core::Request;
use board_server::Board;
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
        "host=127.0.0.1 port={} user=embed sslmode=disable connect_timeout=3",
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
    assert!(store.transaction(|s| Ok(s.messages.is_empty()))?);
    let worker = board.start_background();
    timeout(Duration::from_secs(5), async {
        while store.transaction(|s| Ok(s.messages.is_empty())).unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    worker.shutdown().await?;
    store.transaction(|state| {
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages.values().next().unwrap().text, "time to ship");
        Ok(())
    })?;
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
