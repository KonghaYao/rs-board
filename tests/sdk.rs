//! The same public Rust operations, run over the two transports.
#![cfg(feature = "local")]

use futures_util::StreamExt;
use rs_board::{
    ClaimOptions, Client, EventKind, LocalBoard, NewTask, Post, TaskQuery, TaskState, local_router,
};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

struct TestApp {
    embedded: Client,
    http: Client,
    service: JoinHandle<()>,
    url: String,
    token: String,
}
impl Drop for TestApp {
    fn drop(&mut self) {
        self.service.abort();
    }
}

async fn start() -> anyhow::Result<TestApp> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/api/board", listener.local_addr()?);
    let board = LocalBoard::memory();
    let (app, token) = local_router(board.clone(), &url, "ada");
    let service = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok(TestApp {
        embedded: Client::local_as(board, "local:user:ada", None),
        http: Client::new(&url, Some(token.clone()))?,
        service,
        url,
        token,
    })
}

struct EnvGuard(Vec<(String, Option<std::ffi::OsString>)>);
impl EnvGuard {
    fn set(values: &[(&str, Option<&str>)]) -> Self {
        let mut previous = Vec::with_capacity(values.len());
        for (key, value) in values {
            previous.push(((*key).to_owned(), std::env::var_os(key)));
            // SAFETY: this is the only test in the binary that mutates these
            // variables, and no other test reads BOARD_* or XDG_CONFIG_HOME.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self(previous)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            // SAFETY: restores the values saved by `EnvGuard::set`.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(&key, value),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }
}

#[tokio::test]
async fn env_credentials_construct_a_client_asynchronously() -> anyhow::Result<()> {
    let app = start().await?;
    let config = tempfile::tempdir()?;
    let _env = EnvGuard::set(&[
        ("BOARD_URL", Some(app.url.as_str())),
        ("BOARD_TOKEN", Some(app.token.as_str())),
        ("BOARD_PROFILE", Some("Builder")),
        ("XDG_CONFIG_HOME", Some(config.path().to_str().unwrap())),
    ]);
    let client = Client::from_env().await?;
    assert!(client.http().is_some());
    let post = client.post("work", "from env").await?;
    assert_eq!(post.by.profile.as_deref(), Some("builder"));
    Ok(())
}

#[tokio::test]
async fn local_sqlite_uploads_and_cancelled_subscription_leave_consistent_state()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let client = Client::sqlite(dir.path()).await?;
    let bytes = vec![9, 0, 255, 3];
    let file = client
        .upload("local.bin", "application/octet-stream", bytes.clone())
        .await?;
    let post = client
        .post_with(Post::new("work", "stored").attachment(&file))
        .await?;
    assert_eq!(client.download(&file.id).await?, bytes);

    let mut feed = Box::pin(client.subscribe("0"));
    let first = timeout(Duration::from_secs(5), feed.next())
        .await?
        .unwrap()?;
    assert_eq!(
        first.message.as_ref().map(|message| message.id.as_str()),
        Some(post.id.as_str())
    );

    // Cancelling a pending local long poll must release the board and commit nothing.
    let pending = timeout(Duration::from_millis(100), feed.next()).await;
    assert!(pending.is_err());
    let reply = client.reply(&post.id, "after cancel").await?;
    let next = timeout(Duration::from_secs(5), feed.next())
        .await?
        .unwrap()?;
    assert_eq!(
        next.message.as_ref().map(|message| message.id.as_str()),
        Some(reply.id.as_str())
    );
    let thread = client.thread(&post.id).await?;
    assert_eq!(thread.replies.len(), 1);
    assert_eq!(thread.message.attachments, vec![file.clone()]);
    drop(feed);

    // Reopen proves both the attachment and state reached disk.
    let reopened = Client::sqlite(dir.path()).await?;
    assert_eq!(reopened.download(&file.id).await?, bytes);
    assert_eq!(reopened.thread(&post.id).await?.replies.len(), 1);
    Ok(())
}

#[tokio::test]
async fn typed_feeds_resume_and_deliver_the_same_snapshot() -> anyhow::Result<()> {
    let app = start().await?;
    let start = app.http.events("0", Duration::ZERO).await?.cursor;
    let author = app.embedded.as_profile("builder");
    let root = author.post("work/feed", "before").await?;
    author.edit(&root.id, "after").await?;
    let first = app.embedded.events(&start, Duration::ZERO).await?;
    let expected = first
        .events
        .iter()
        .find(|e| e.kind == EventKind::MessagePosted)
        .unwrap();
    assert_eq!(expected.message.as_ref().unwrap().text, "before");
    for client in [&app.embedded, &app.http] {
        let mut feed = Box::pin(client.subscribe(&start));
        let next = timeout(Duration::from_secs(5), feed.next())
            .await?
            .unwrap()?;
        assert_eq!(next, *expected);
        drop(feed);
        let mut resumed = Box::pin(client.subscribe(next.cursor));
        let edit = timeout(Duration::from_secs(5), resumed.next())
            .await?
            .unwrap()?;
        assert_eq!(edit.kind, EventKind::MessageEdited);
        assert_eq!(edit.message.as_ref().unwrap().text, "after");
        assert_eq!(edit.id, edit.cursor);
    }
    Ok(())
}

#[tokio::test]
async fn compare_revision_conflicts_and_binary_error_codes() -> anyhow::Result<()> {
    let app = start().await?;
    for client in [&app.embedded, &app.http] {
        let post = client.post("project/a", "v1").await?;
        client
            .edit_if_revision(&post.id, "v2", post.revision)
            .await?;
        let conflict = client
            .edit_if_revision(&post.id, "stale", post.revision)
            .await
            .unwrap_err();
        assert_eq!(conflict.code(), Some("revision_conflict"));
        assert_eq!(conflict.status(), Some(409));
        let err = client.download("absent").await.unwrap_err();
        assert_eq!(err.status(), Some(404));
        assert_eq!(err.code(), Some("attachment_not_found"));
        let thread = client.thread(&post.id).await?;
        assert_eq!(thread.message.text, "v2");
    }
    Ok(())
}

#[tokio::test]
async fn compete_and_resume_the_winning_claim_after_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (id, next_id, profile, saved) = {
        let client = Client::sqlite(dir.path()).await?;
        let root = client.create_task("build", "compile").await?;
        let next = client
            .create_task_with(NewTask::new("build", "test").needs([&root.id]))
            .await?;
        let a = client.as_profile("a");
        let b = client.as_profile("b");
        let (l, r) = tokio::join!(a.claim_ready("build"), b.claim_ready("build"));
        let (owner, claim) = match (l?, r?) {
            (Some(claim), None) => ("a", claim),
            (None, Some(claim)) => ("b", claim),
            _ => panic!("one ready item must have exactly one holder"),
        };
        let saved = serde_json::to_value(claim.proof())?;
        let token = saved["token"].as_str().unwrap();
        assert!(!format!("{:?}", claim.proof()).contains(token));
        assert!(!serde_json::to_string(claim.message())?.contains(token));
        assert_eq!(claim.id(), root.id);
        (root.id, next.id, owner, saved)
    };
    let worker = Client::sqlite(dir.path()).await?.as_profile(profile);
    let holder = worker
        .resume_claim(serde_json::from_value(saved)?, Duration::from_secs(90))
        .await?;
    assert_eq!(holder.id(), id);
    assert_eq!(
        holder.complete("ok").await?.task.unwrap().state,
        TaskState::Completed
    );
    let list = worker
        .tasks_with(TaskQuery::new("build").state(TaskState::Ready))
        .await?;
    assert_eq!(list.tasks.len(), 1);
    assert_eq!(list.tasks[0].message.id, next_id);
    Ok(())
}

#[tokio::test]
async fn queue_filters_wait_for_a_matching_task_and_reject_old_proofs() -> anyhow::Result<()> {
    let app = start().await?;
    let worker = app.http.as_profile("worker");
    let (ready, created) = tokio::join!(
        worker.claim_ready_with(
            "build",
            ClaimOptions::default()
                .label("stage", "test")
                .wait(Duration::from_secs(2))
        ),
        async {
            app.embedded
                .create_task_with(NewTask::new("build", "first").label("stage", "build"))
                .await?;
            app.embedded
                .create_task_with(NewTask::new("build", "second").label("stage", "test"))
                .await
        }
    );
    let claim = ready?.expect("matching task");
    assert_eq!(claim.id(), created?.id);
    let saved = claim.proof().clone();
    claim.release().await?;
    let mut current = worker.claim(claim.id()).await?;
    assert!(current.epoch() > claim.epoch());
    let error = worker
        .resume_claim(saved, Duration::from_secs(60))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), Some("claim_lost"));
    current.renew(Duration::from_secs(60)).await?;
    current.complete("ok").await?;
    Ok(())
}

#[tokio::test]
async fn posts_and_attachments_survive_a_transport_change() -> anyhow::Result<()> {
    let app = start().await?;
    let data = vec![1, 255, 2, 0, 14];
    let file = app
        .embedded
        .upload("更新.log", "application/octet-stream", data.clone())
        .await?;
    let post = app
        .embedded
        .post_with(Post::new("reviews", "log").attachment(&file).id("log-1"))
        .await?;
    assert_eq!(app.http.download(&file.id).await?, data);
    assert_eq!(app.http.posted("log-1").await?.id, post.id);
    app.http.as_profile("review").reply(&post.id, "OK").await?;
    let thread = app.embedded.thread(&post.id).await?;
    assert_eq!(thread.replies[0].by.profile.as_deref(), Some("review"));
    assert_eq!(thread.message.attachments[0], file);
    Ok(())
}

#[tokio::test]
async fn profiles_and_relative_paths_have_one_meaning_on_both_transports() -> anyhow::Result<()> {
    let app = start().await?;
    for client in [&app.embedded, &app.http] {
        let profile = client.as_profile("Builder/QA;avatar=https://example.org/qa.png");
        let posted = profile.post("qa", "ready").await?;
        assert_eq!(posted.by.profile.as_deref(), Some("builder/qa"));
        assert_eq!(
            posted.author.unwrap().avatar.as_deref(),
            Some("https://example.org/qa.png")
        );
        assert_eq!(profile.get("me").await?["profile"], "builder/qa");
        let error = client
            .as_profile("invalid name")
            .post("qa", "rejected")
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some("invalid_profile"));
    }
    Ok(())
}

#[tokio::test]
async fn oversized_attachments_have_a_board_status_in_both_modes() -> anyhow::Result<()> {
    let app = start().await?;
    for client in [&app.embedded, &app.http] {
        let error = client
            .upload(
                "large.bin",
                "application/octet-stream",
                vec![0; 8 * 1024 * 1024 + 1],
            )
            .await
            .unwrap_err();
        assert_eq!(error.status(), Some(413));
        assert_eq!(error.code(), Some("too_large"));
    }
    Ok(())
}

#[tokio::test]
async fn independent_sqlite_clients_observe_external_writes_and_fence_stale_proofs()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    // Independent stores and Notify instances, as in two stdio processes.
    let a = Client::sqlite(dir.path()).await?.as_profile("a");
    let b = Client::sqlite(dir.path()).await?.as_profile("b");
    let cursor = a.events("0", Duration::ZERO).await?.cursor;
    let mut waiting = Box::pin(a.events(&cursor, Duration::from_secs(10)));
    assert!(
        timeout(Duration::from_millis(50), &mut waiting)
            .await
            .is_err()
    );
    let task = b.create_task("work", "only once").await?;
    let page = timeout(Duration::from_secs(3), waiting).await??;
    assert!(
        page.events
            .iter()
            .any(|e| e.message.as_ref().is_some_and(|m| m.id == task.id))
    );
    assert!(
        a.events(&page.cursor, Duration::ZERO)
            .await?
            .events
            .is_empty()
    );

    let (left, right) = tokio::join!(a.claim_ready("work"), b.claim_ready("work"));
    let (first, other) = match (left?, right?) {
        (Some(claim), None) => (claim, &b),
        (None, Some(claim)) => (claim, &a),
        _ => panic!("independent connections must not double-claim"),
    };
    let proof = first.proof().clone();
    first.release().await?;
    let second = other.claim_ready("work").await?.unwrap();
    assert!(second.epoch() > first.epoch());
    let restarted = Client::sqlite(dir.path()).await?;
    let stale = restarted
        .resume_claim(proof, Duration::from_secs(60))
        .await
        .unwrap_err();
    assert_eq!(stale.code(), Some("claim_lost"));
    second.complete("ok").await?;
    assert_eq!(
        restarted
            .thread(&task.id)
            .await?
            .message
            .task
            .unwrap()
            .state,
        TaskState::Completed
    );
    Ok(())
}

#[tokio::test]
async fn shared_project_commands_are_versioned_on_both_transports() -> anyhow::Result<()> {
    use rs_board::{ProjectChange::*, ProjectEdit, ProjectRole, ProjectState, Resource};
    let app = start().await?;
    let board = app.embedded.clone();
    let http = app.http.clone();
    let p = board
        .create_project("文档", "guide", "review")
        .await?
        .project;
    let v = http
        .update_project(
            &p,
            Add(Resource::Rule {
                name: "验收",
                value: "Rust & 测试",
                globs: &["src/**/*.rs"],
            }),
        )
        .await?;
    assert_eq!(v, board.project(&p.id).await?);
    let conflict = board.update_project(&p, Archive(true)).await.unwrap_err();
    assert_eq!(conflict.code(), Some("project_conflict"));
    assert_eq!(
        board
            .projects_with(ProjectState::All, "Rust & 测试")
            .await?[0]
            .id,
        p.id
    );
    let p = v.project;
    let id = &p.resources[0].id;
    let v = board
        .update_project(
            &p,
            Replace(
                id,
                Resource::Note {
                    name: "备注",
                    value: "one",
                },
            ),
        )
        .await?;
    let v = http
        .update_project(
            &v.project,
            Edit(ProjectEdit {
                instructions: Some(""),
                ..Default::default()
            }),
        )
        .await?;
    assert!(v.project.instructions.is_empty());
    let v = http
        .update_project(
            &v.project,
            Member("local:user:bob", Some(ProjectRole::Viewer)),
        )
        .await?;
    let v = board.update_project(&v.project, Pin(true)).await?;
    assert!(v.pinned);
    let v = http.update_project(&v.project, Remove(id)).await?;
    assert!(v.project.resources.is_empty());
    let v = board.update_project(&v.project, Archive(true)).await?;
    assert!(http.projects().await?.is_empty());
    assert_eq!(
        http.projects_with(ProjectState::Archived, "").await?[0].id,
        p.id
    );
    let v = http.update_project(&v.project, Archive(false)).await?;
    assert_eq!(v.project.members["local:user:bob"], ProjectRole::Viewer);
    assert!(http.project("../me").await.is_err());
    Ok(())
}

#[tokio::test]
async fn project_moves_check_both_revisions_and_never_drop_the_source() -> anyhow::Result<()> {
    use rs_board::{ProjectChange::*, Resource};
    let app = start().await?;
    let a = &app.http;
    let b = &app.embedded;
    let source = a.create_project("source", "", "").await?.project;
    let target = b.create_project("destination", "", "").await?.project;
    let thread = a.post("dev", "shared thread").await?;
    let add = || {
        Add(Resource::Thread {
            name: "alias",
            value: &thread.id,
        })
    };
    let source = a.update_project(&source, add()).await?.project;
    let id = &source.resources[0].id;
    let target2 = b.update_project(&target, add()).await?.project;
    for (other, code) in [
        (&target, "project_conflict"),
        (&target2, "duplicate_resource"),
        (&source, "invalid_project"),
    ] {
        assert_eq!(
            a.update_project(&source, Move(id, other))
                .await
                .unwrap_err()
                .code(),
            Some(code)
        );
        assert_eq!(b.project(&source.id).await?.project, source);
        assert_eq!(b.project(&target.id).await?.project, target2);
    }
    let empty = b
        .update_project(&target2, Remove(&target2.resources[0].id))
        .await?
        .project;
    let updated = a.update_project(&source, Move(id, &empty)).await?.project;
    assert!(updated.resources.is_empty());
    let full = b.project(&target.id).await?.project;
    assert_eq!(full.resources, source.resources);
    assert_eq!(full.version, empty.version + 1);
    assert_eq!(updated.version, source.version + 1);
    assert_eq!(a.thread(&thread.id).await?.message.text, "shared thread");
    Ok(())
}

#[tokio::test]
async fn project_resource_names_keep_source_and_alias_separate() -> anyhow::Result<()> {
    use rs_board::{ProjectChange::Add, Resource};
    let app = start().await?;
    let view = app.http.create_project("files", "", "").await?;
    let file = app
        .http
        .upload("report.pdf", "application/pdf", vec![42])
        .await?;
    let alias = Resource::Attachment {
        name: "预览",
        value: &file.id,
    };
    let linked = app
        .embedded
        .update_project(&view.project, Add(alias))
        .await?;
    let row = &linked.project.resources[0];
    assert_eq!(row.source_name.as_deref(), Some("report.pdf"));
    assert_eq!(row.custom_name.as_deref(), Some("预览"));
    assert_eq!(row.name, "预览");
    assert_eq!(app.http.project(&view.project.id).await?, linked);
    Ok(())
}
