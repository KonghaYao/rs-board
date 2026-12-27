//! The SDK talks to a separate HTTP listener for each test.
use board_client::Board as Client;
use board_server::{Board, local_router};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpListener;

async fn start(board: Board) -> Client {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/api/board", socket.local_addr().unwrap());
    let (app, token) = local_router(board, &url, "editor");
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Client::new(&url, Some(token)).unwrap()
}

#[tokio::test]
async fn embedded_and_http_handles_share_a_board() -> anyhow::Result<()> {
    let board = Board::memory();
    let sdk = start(board.clone()).await;
    let msg = board.post("review", "first").await?;
    let id = msg["id"].as_str().unwrap();
    sdk.as_profile("audit").reply(id, "已确认").await?;
    let thread = board.thread(id).await?;
    assert_eq!(thread["replies"][0]["text"], "已确认");
    assert_eq!(thread["replies"][0]["by"]["profile"], "audit");
    assert_eq!(sdk.whoami().await?["actor"], "local:user:editor");
    Ok(())
}

#[tokio::test]
async fn local_credential_is_instance_specific() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let unauthenticated = Client::new(cli.url(), None)?;
    assert_eq!(unauthenticated.discovery().await?["url"], cli.url());
    let err = unauthenticated.whoami().await.unwrap_err();
    assert_eq!(err.downcast_ref::<board_core::Error>().unwrap().status, 401);
    let restricted = cli.with_can("review=read");
    let err = restricted.post("review", "not writable").await.unwrap_err();
    assert_eq!(err.downcast_ref::<board_core::Error>().unwrap().status, 403);
    let msg = cli.post("review", "visible").await?;
    assert_eq!(
        restricted.thread(msg["id"].as_str().unwrap()).await?["message"],
        msg
    );
    Ok(())
}

#[tokio::test]
async fn files_and_threads_survive_a_fresh_handle() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let cli = start(Board::sqlite(temp.path()).await?).await;
    let content = "✅".as_bytes().to_vec();
    let file = cli
        .upload("确认.txt", "text/plain", content.clone())
        .await?;
    let id = file["id"].as_str().unwrap();
    assert_eq!(file["name"], "确认.txt");
    let msg = cli
        .post_with(json!({"channel":"files","text":"read","attachments":[id]}))
        .await?;
    let another = start(Board::sqlite(temp.path()).await?).await;
    let body = another.thread(msg["id"].as_str().unwrap()).await?;
    assert_eq!(body["message"]["attachments"][0], file);
    assert_eq!(another.download(id).await?, content);
    Ok(())
}

#[tokio::test]
async fn leases_are_exclusive_across_parallel_clients() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let task = cli.create_task("dispatch", "send one reply").await?;
    let id = task["id"].as_str().unwrap();
    let (a, b) = tokio::join!(cli.claim(id), cli.claim(id));
    assert_ne!(a.is_ok(), b.is_ok());
    let claim = a.or(b)?;
    let held = cli.held(id, claim.proof().clone(), task.clone());
    assert!(held.renew(90).await?["until"].is_string());
    held.complete("done").await?;
    assert!(claim.release().await.is_err());
    assert!(
        cli.claim_ready(json!({"channel":"dispatch"}))
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn split_plan_and_retry_return_original_order() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let mut rows: Vec<Value> = (0..103)
        .map(|i| json!({"key":i.to_string(),"text":format!("item {i}")}))
        .collect();
    rows[0]["needs"] = json!([{"key":"102"}]);
    rows[101]["needs"] = json!([{"key":"0"}]);
    let made = cli
        .create_tasks_in_chunks("work", &rows, Some("delivery"))
        .await?;
    assert_eq!(made.len(), rows.len());
    for (sent, got) in rows.iter().zip(&made) {
        assert_eq!(sent["text"], got["text"])
    }
    assert_eq!(made[101]["task"]["needs"], json!([made[0]["id"]]));
    assert_eq!(made[0]["task"]["needs"], json!([made[102]["id"]]));
    assert_eq!(
        made,
        cli.create_tasks_in_chunks("work", &rows, Some("delivery"))
            .await?
    );
    rows[101]["text"] = json!("change");
    let failure = cli
        .create_tasks_in_chunks("work", &rows, Some("delivery"))
        .await
        .unwrap_err();
    assert_eq!(failure.created.iter().flatten().count(), 100);
    assert_eq!(
        failure
            .cause
            .downcast_ref::<board_core::Error>()
            .unwrap()
            .code,
        "duplicate_id"
    );
    Ok(())
}

#[tokio::test]
async fn stream_resumes_at_cursor_and_poll_waits() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let first = cli.post("feed", "first").await?;
    let mut stream = Box::pin(cli.subscribe(json!({"after":"0","channel":"feed"})));
    let v = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await?
        .unwrap()?;
    assert_eq!(v["message"]["id"], first["id"]);
    drop(stream);
    let next = json!({"after":v["cursor"],"channel":"feed"});
    let mut stream = Box::pin(cli.subscribe(next.clone()));
    cli.post("elsewhere", "xyz").await?;
    let (result, posted) = tokio::join!(cli.wait(next.clone(), Duration::from_secs(3)), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cli.post("feed", "second").await
    });
    let posted = posted?;
    let resumed = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await?
        .unwrap()?;
    assert_eq!(result?.unwrap(), resumed);
    assert_eq!(resumed["message"]["id"], posted["id"]);
    assert!(
        cli.wait(
            json!({"after":resumed["cursor"]}),
            Duration::from_millis(80)
        )
        .await?
        .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn edit_labels_and_inbox_use_the_same_thread() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let m = cli.post("tasks", "one").await?;
    let id = m["id"].as_str().unwrap();
    cli.edit(id, "two", None).await?;
    cli.label(id, json!({"set":{"progress":"done"}})).await?;
    cli.react(id, "👍", false).await?;
    let page = cli
        .threads(json!({"channel":"tasks","label":{"progress":"done"}}))
        .await?;
    assert_eq!(page["threads"][0]["message"]["text"], "two");
    cli.inbox_add(id).await?;
    assert_eq!(
        cli.inbox(json!({})).await?["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    cli.mark(id, false).await?;
    assert_eq!(cli.inbox_remove(id).await?["removed"], true);
    cli.delete(id, None).await?;
    Ok(())
}

#[tokio::test]
async fn watcher_replies_once_in_its_profile() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let mut runner = board_client::Watchers::new(cli.clone());
    runner.watch("reviewer", "review", |board, event| async move {
        let id = event["message"]["id"].as_str().unwrap();
        board.reply(id, "received").await?;
        Ok(())
    });
    runner.register().await?;
    cli.post("other", "unrelated").await?;
    let root = cli.post("review", "ready").await?;
    assert_eq!(runner.step(Duration::ZERO).await?, 1);
    let thread = cli.thread(root["id"].as_str().unwrap()).await?;
    assert_eq!(thread["replies"][0]["by"]["profile"], "reviewer");
    assert_eq!(runner.step(Duration::ZERO).await?, 0);
    Ok(())
}

#[tokio::test]
async fn sdk_accepts_uploads_and_returns_mentions_across_writes() -> anyhow::Result<()> {
    let sdk = start(Board::memory()).await;
    let file = sdk
        .upload("worker.txt", "text/plain", b"result".to_vec())
        .await?;
    let root = sdk
        .post_with(json!({"channel":"reports","text":"@nobody please review","attachments":[file]}))
        .await?;
    assert_eq!(root["attachments"][0], file);
    assert_eq!(root["mentions"][0]["actor"], Value::Null);
    assert_eq!(root["mentions"].as_array().unwrap().len(), 1);
    let id = root["id"].as_str().unwrap();
    let response = sdk
        .reply_with(id, json!({"text":"@nobody done","attachments":[]}))
        .await?;
    assert_eq!(response["mentions"].as_array().unwrap().len(), 1);
    let scheduled = sdk
        .schedule(json!({"re":id,"text":"@nobody tomorrow","in":"1d","attachments":[file]}))
        .await?;
    assert_eq!(scheduled["mentions"].as_array().unwrap().len(), 1);
    let jobs = sdk.schedules(json!({"re":id})).await?;
    assert_eq!(jobs[0]["id"], scheduled["id"]);
    assert_eq!(
        sdk.cancel_schedule(scheduled["id"].as_str().unwrap())
            .await?["canceled"],
        true
    );
    let task = sdk
        .create_task_with(json!({"channel":"reports","text":"@nobody run","attachments":[file]}))
        .await?;
    assert_eq!(task["task"]["attachments"][0], file);
    assert_eq!(task["mentions"].as_array().unwrap().len(), 1);
    let batch = sdk
        .create_many(
            "reports",
            &[json!({"text":"next","attachments":[file]})],
            None,
        )
        .await?;
    assert_eq!(batch[0]["attachments"][0], file);
    Ok(())
}

#[tokio::test]
async fn sdk_claim_uses_server_token_and_tracks_renewed_deadline() -> anyhow::Result<()> {
    let sdk = start(Board::memory()).await;
    let token = "A".repeat(43);
    let claim = sdk
        .create_claimed_task(json!({"channel":"work","text":"job","lease":30,"token":token}))
        .await?;
    assert_eq!(claim.epoch(), Some(1));
    assert_eq!(claim.token(), Some(token.as_str()));
    assert_eq!(claim.until(), claim.task["task"]["claim"]["until"].as_str());
    assert_eq!(claim.proof(), &json!({"epoch":1,"token":token}));
    let resumed = sdk.claim_with(claim.id(), json!({"token":token})).await?;
    assert_eq!(resumed.proof(), claim.proof());
    let fresh = resumed.renewed(Some(60.0)).await?;
    assert_eq!(fresh.proof(), claim.proof());
    assert!(fresh.until() > claim.until());
    let blocked = fresh.block_with("decision", "approval").await?;
    assert_eq!(blocked["task"]["blocked"]["kind"], "approval");
    assert_eq!(
        sdk.unblock_task(fresh.id()).await?["task"]["state"],
        "ready"
    );
    let second = sdk
        .claim_ready(json!({"channel":"work","wait":30}))
        .await?
        .unwrap();
    assert_eq!(second.epoch(), Some(2));
    let done = second.complete_without_result().await?;
    assert_eq!(done["task"]["state"], "completed");
    assert_eq!(
        sdk.tasks_with(json!({"state":"all","channel":"work"}))
            .await?["tasks"][0]["message"]["id"],
        done["id"]
    );
    Ok(())
}

#[tokio::test]
async fn sdk_actor_batches_and_private_channel_grants() -> anyhow::Result<()> {
    let sdk = start(Board::memory()).await;
    sdk.post("demo", "hi").await?;
    let me = sdk.whoami().await?;
    let mut ids: Vec<_> = (0..100).map(|i| format!("local:user:missing{i}")).collect();
    ids.push(me["actor"].as_str().unwrap().into());
    let page = sdk
        .actors(json!({"id":ids,"handle":[me["handle"]],"limit":1}))
        .await?;
    assert_eq!(page["actors"].as_array().unwrap().len(), 1);
    assert_eq!(page["actors"][0]["id"], me["actor"]);
    assert!(page["next"].is_null());
    assert_eq!(sdk.actors(json!({"id":[]})).await?["actors"], json!([]));
    let made = sdk.create_private_channel("private").await?;
    assert_eq!(made["grants"].as_array().unwrap().len(), 2);
    let err = sdk.create_private_channel("private").await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<board_core::Error>().unwrap().code,
        "channel_granted"
    );
    let err = sdk.create_private_channel("demo").await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<board_core::Error>().unwrap().code,
        "channel_exists"
    );
    Ok(())
}

#[tokio::test]
async fn profile_identity_carries_the_avatar_and_principal_on_the_wire() -> anyhow::Result<()> {
    let cli = start(Board::memory()).await;
    let base = cli.whoami().await?;
    assert_eq!(base["kind"], "person");
    assert!(base.get("via").is_none());
    assert_eq!(base["profile"], Value::Null);
    let caller = cli.as_profile("Builder/QA;avatar=\"https://example.org/avatar.svg\"");
    let actor = caller.whoami().await?;
    assert_eq!(actor["profile"], "builder/qa");
    assert_eq!(actor["kind"], "agent");
    assert_eq!(actor["actor"], "local:user:editor+builder/qa");
    assert_eq!(actor["principal"], base["principal"]);
    assert_eq!(actor["name"], "builder");
    assert_eq!(actor["handle"], "editor/builder/qa");
    assert_eq!(actor["avatar"], "https://example.org/avatar.svg");
    assert_eq!(actor["via"], json!({"name":"editor","environment":null}));
    let msg = caller.post("review", "can you check this?").await?;
    assert_eq!(msg["by"]["profile"], actor["profile"]);
    assert_eq!(msg["author"]["avatar"], actor["avatar"]);
    assert_eq!(msg["author"]["via"], actor["via"]);
    Ok(())
}

#[tokio::test]
async fn binary_download_uses_the_same_access_and_metadata_as_the_record() -> anyhow::Result<()> {
    let board = Board::memory();
    let uploader = start(board.clone()).await;
    let data = vec![0, 1, 255, 128];
    let file = uploader
        .upload("data.bin", "application/octet-stream", data.clone())
        .await?;
    let id = file["id"].as_str().unwrap();
    assert_eq!(
        file,
        json!({"id":id,"name":"data.bin","type":"application/octet-stream","size":4})
    );
    let route = format!("/attachments/{id}");
    let mut reader = board_core::Request::new("GET", &route).as_user("local:user:reader", None);
    reader.headers["x-board-can"] = json!("docs=read");
    assert_eq!(
        board.execute(&reader).await.unwrap_err().code,
        "attachment_not_found"
    );
    uploader
        .post_with(json!({"channel":"docs","text":"document","attachments":[id]}))
        .await?;
    assert_eq!(board.execute(&reader).await?, file);
    let response = uploader
        .request(axum::http::Method::GET, &route)
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        file["type"].as_str().unwrap()
    );
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename*=UTF-8''data%2Ebin"
    );
    assert_eq!(response.bytes().await?.as_ref(), data);
    Ok(())
}

#[tokio::test]
async fn http_upload_without_permission_returns_403_and_writes_no_attachment_file()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let cli = start(Board::sqlite(temp.path()).await?).await;
    let restricted = cli.with_can("docs=read");
    let err = restricted
        .upload("blocked.txt", "text/plain", vec![1, 2, 3])
        .await
        .unwrap_err();
    let error = err.downcast_ref::<board_core::Error>().unwrap();
    assert_eq!((error.status, error.code.as_str()), (403, "forbidden"));
    let attachments = temp.path().join("local/board/attachments");
    assert!(
        !attachments.exists()
            || std::fs::read_dir(&attachments)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false),
        "a rejected upload left files behind"
    );
    let file = cli.upload("ok.txt", "text/plain", vec![7]).await?;
    assert_eq!(cli.download(file["id"].as_str().unwrap()).await?, vec![7]);
    Ok(())
}
