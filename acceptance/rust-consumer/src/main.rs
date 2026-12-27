//! A standalone application using the public rs-board dependency.
use rs_board::{Client, EventKind, LocalBoard, Message, Post, Result, TaskState, local_router};
use std::time::Duration;
use tokio::net::TcpListener;

async fn exercise(client: &Client, peer: &Client, channel: &str) -> Result<()> {
    let before = client.events("0", Duration::ZERO).await?.cursor;
    let topic: Message = client.post(channel, "Review the report").await?;
    let reply = client
        .as_profile("reviewer")
        .reply(&topic.id, "已确认")
        .await?;
    let thread = peer.thread(&topic.id).await?;
    assert_eq!(thread.message.id, topic.id);
    assert_eq!(thread.replies.len(), 1);
    assert_eq!(thread.replies[0].id, reply.id);
    assert_eq!(thread.replies[0].text, "已确认");
    assert_eq!(thread.replies[0].by.profile.as_deref(), Some("reviewer"));

    let content = "report ✅\n".as_bytes();
    let file = client
        .upload("report.txt", "text/plain", content.to_vec())
        .await?;
    let report = client
        .post_with(Post::new(channel, "Report").attachment(&file))
        .await?;
    assert_eq!(report.attachments.as_slice(), std::slice::from_ref(&file));
    assert_eq!(client.download(&file.id).await?, content);
    assert_eq!(peer.download(&file.id).await?, content);

    let project = client
        .create_project(channel, "Reports", "Read the source")
        .await?;
    let linked = client
        .update_project(
            &project.project,
            rs_board::ProjectChange::Add(rs_board::Resource::Thread {
                name: "",
                value: &topic.id,
            }),
        )
        .await?;
    assert_eq!(client.project(&project.project.id).await?, linked);
    assert_eq!(linked.project.resources[0].value, topic.id);

    let task = client.create_task(channel, "File the report").await?;
    assert_eq!(task.task.as_ref().unwrap().state, TaskState::Ready);
    let mut claim = client.claim(&task.id).await?;
    assert_eq!(
        claim.message().task.as_ref().unwrap().state,
        TaskState::Claimed
    );
    claim.renew(Duration::from_secs(90)).await?;
    let done = claim.complete("Filed").await?;
    assert_eq!(done.task.unwrap().state, TaskState::Completed);
    let persisted = peer.thread(&task.id).await?.message.task.unwrap();
    assert_eq!(persisted.result.as_deref(), Some("Filed"));
    assert!(client.claim_ready(channel).await?.is_none());

    let page = client.events(&before, Duration::ZERO).await?;
    assert_ne!(page.cursor, before);
    assert!(page.events.iter().any(|event| {
        event.kind == EventKind::TaskCompleted
            && event.message.as_ref().is_some_and(|m| m.id == task.id)
    }));
    assert!(
        client
            .events(&page.cursor, Duration::ZERO)
            .await?
            .events
            .is_empty()
    );
    let missing = client.thread("9999999").await.unwrap_err();
    assert_eq!(missing.status(), Some(404));
    assert_eq!(missing.code(), Some("message_not_found"));
    println!("{channel} passed messages, profile, attachments, tasks, events and errors");
    Ok(())
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut host = <sqlx::SqliteConnection as sqlx::Connection>::connect("sqlite::memory:").await?;
    sqlx::query("CREATE TABLE reviews (task_id TEXT)")
        .execute(&mut host)
        .await?;
    let dir = tempfile::tempdir()?;
    let local = Client::sqlite(dir.path()).await?;
    let task = local.create_task("reviews", "Record this task").await?;
    sqlx::query("INSERT INTO reviews VALUES (?)")
        .bind(&task.id)
        .execute(&mut host)
        .await?;
    drop(local);
    let reopened = Client::sqlite(dir.path()).await?;
    let id: String = sqlx::query_scalar("SELECT task_id FROM reviews")
        .fetch_one(&mut host)
        .await?;
    assert_eq!(reopened.thread(&id).await?.message.id, task.id);
    println!("Host SQLx and embedded SQLite passed task lookup after reopen");

    let board = LocalBoard::memory();
    let embedded = Client::local(board.clone());
    let socket = TcpListener::bind(("127.0.0.1", 0)).await?;
    let origin = format!("http://{}", socket.local_addr()?);
    let url = format!("{origin}/api/board");
    let (router, token) = local_router(board, &url, "editor");
    let inspector =
        rs_board::inspector::routes(url.clone(), Some(token.clone()), "/inspect".into(), None);
    let router = router.merge(inspector);
    let server = tokio::spawn(async move { axum::serve(socket, router).await });
    let http = Client::new(&url, Some(token))?;
    exercise(&embedded, &http, "embedded").await?;
    exercise(&http, &embedded, "http").await?;
    let asset = rs_board::http::Board::new(&origin, None)?
        .request(axum::http::Method::GET, "/inspect/app.js")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(asset.status(), axum::http::StatusCode::OK);
    assert!(!asset.bytes().await?.is_empty());
    println!("Inspector served its JavaScript on the shared listener");
    server.abort();
    #[cfg(feature = "postgres")]
    if std::env::args().any(|arg| arg == "--postgres") {
        let url = std::env::var("BOARD_TEST_POSTGRES")?;
        // Race two independent applications opening the same empty schema.
        let (a, b) = tokio::try_join!(Client::postgres(&url), Client::postgres(&url))?;
        exercise(&a, &b, "postgres").await?;
        let task = a.create_task("postgres", "persist").await?;
        let proof = b.claim(&task.id).await?.proof().clone();
        drop((a, b));
        let reopened = Client::postgres(url).await?;
        let held = reopened
            .resume_claim(proof, Duration::from_secs(60))
            .await?;
        let done = held.complete("stored").await?;
        assert_eq!(done.task.unwrap().state, TaskState::Completed);
        println!("PostgreSQL passed concurrent startup and claim recovery");
    }
    Ok(())
}
