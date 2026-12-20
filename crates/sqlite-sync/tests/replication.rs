//! Exercise the public SDK, the HTTP protocol and independent on-disk databases together.
use anyhow::Result;
use axum::{Json, Router, body, middleware};
use rusqlite::Connection;
use sqlite_sync::{Change, Open, Page, Push, Receipt, Schema, client::Client, server::Server};
use std::path::Path;
use tokio::net::TcpListener;
use uuid::Uuid;

const TOKEN: &str = "replication-tests-only";
const SEED: &str = "INSERT INTO notes(id,title,body,color) VALUES('x','draft','text','gray')";

const BOTH: &str = "INSERT INTO notes(id,title,body,color) VALUES
                    ('x','draft','text','gray'), ('y','draft','draft','draft')";

fn router(path: &Path) -> Result<Router> {
    Ok(Server::open(path, Schema::notes(), "notes", TOKEN)?.router())
}

async fn serve(app: Router) -> Result<String> {
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", socket.local_addr()?);
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Ok(url)
}

fn write(client: &mut Client, sql: &str) -> Result<String> {
    Ok(client
        .write(|db| {
            db.execute_batch(sql)?;
            Ok(())
        })?
        .expect("one pending transaction"))
}

fn title(path: &Path) -> Result<String> {
    Ok(Connection::open(path)?
        .query_row("SELECT title FROM notes WHERE id='x'", [], |r| r.get(0))?)
}

#[tokio::test]
async fn rejection_is_atomic_and_both_outcomes_are_idempotent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("server");
    let url = serve(router(&db)?).await?;
    let mut client = Client::open(dir.path().join("a"), Schema::notes(), "notes")?;
    write(&mut client, BOTH)?;
    client.sync(&url, TOKEN).await?;
    let base = format!("{url}/v1/datasets/notes");
    let http = reqwest::Client::builder().no_proxy().build()?;
    let state: Open = http
        .post(format!("{base}/open"))
        .bearer_auth(TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(state.head, 1);
    let field = |s: &str| Some([("title".to_owned(), Some(s.to_owned()))].into());
    let patch = |id: &str, old: &str| Change {
        table: "notes".into(),
        id: id.into(),
        before: field(old),
        after: field("edited"),
    };
    let rejected = Push {
        anchor: state.anchor,
        epoch: state.epoch,
        schema: state.schema,
        replica: Uuid::new_v4().to_string(),
        op: Uuid::new_v4().to_string(),
        base: 1,
        changes: vec![patch("x", "draft"), patch("y", "wrong")],
    };
    let push = |op: &Push| {
        http.post(format!("{base}/push"))
            .bearer_auth(TOKEN)
            .json(op)
            .send()
    };
    let mut invalid = rejected.clone();
    invalid.changes[0].table = "unregistered".into();
    assert_eq!(push(&invalid).await?.status(), 400);
    invalid = rejected.clone();
    invalid.epoch = Uuid::new_v4().to_string();
    assert_eq!(push(&invalid).await?.status(), 409);
    // Invalid envelopes did not consume this operation ID.
    let no = push(&rejected)
        .await?
        .error_for_status()?
        .json::<Receipt>()
        .await?;
    assert!(no.conflict.is_some() && no.seq.is_none());
    assert_eq!(title(&db)?, "draft");
    let mut valid = rejected.clone();
    valid.changes.pop();
    assert_eq!(push(&valid).await?.status(), 409);
    valid.op = Uuid::new_v4().to_string();
    let yes = push(&valid)
        .await?
        .error_for_status()?
        .json::<Receipt>()
        .await?;
    assert_eq!(yes.seq, Some(2));
    assert_eq!(title(&db)?, "edited");
    for (request, expected) in [(&valid, yes), (&rejected, no)] {
        assert_eq!(
            push(request)
                .await?
                .error_for_status()?
                .json::<Receipt>()
                .await?,
            expected
        );
    }
    assert_eq!(client.sync(&url, TOKEN).await?.cursor, 2);
    Ok(())
}

#[tokio::test]
async fn queued_edits_detect_aba_and_reused_keys_across_pages() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("server");
    let url = serve(router(&db)?).await?;
    let open = |name| Client::open(dir.path().join(name), Schema::notes(), "notes");
    let (mut a, mut b, mut c) = (open("a")?, open("b")?, open("c")?);
    write(&mut a, BOTH)?;
    for client in [&mut a, &mut b, &mut c] {
        assert_eq!(client.sync(&url, TOKEN).await?.cursor, 1);
    }
    write(&mut b, "UPDATE notes SET color='blue' WHERE id='x'")?;
    let aba = write(&mut b, "UPDATE notes SET title='offline' WHERE id='x'")?;
    let stale = write(&mut c, "UPDATE notes SET body='offline' WHERE id='y'")?;
    // Match both stale preimages exactly. The intervening commits must still count.
    write(&mut a, "UPDATE notes SET title='temp' WHERE id='x'")?;
    write(&mut a, "UPDATE notes SET title='draft' WHERE id='x'")?;
    write(&mut a, "DELETE FROM notes WHERE id='y'")?;
    write(
        &mut a,
        "INSERT INTO notes VALUES('y','draft','draft','draft')",
    )?;
    for n in 0..32 {
        write(&mut a, &format!("UPDATE notes SET body='{n}' WHERE id='x'"))?;
    }
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 37);
    for (client, op) in [(&mut b, aba), (&mut c, stale)] {
        let status = client.sync(&url, TOKEN).await?;
        assert_eq!(
            (status.cursor, status.pending, status.conflicts),
            (38, 0, 1)
        );
        assert_eq!(client.conflicts()?[0].op, op);
    }
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 38);
    for name in ["server", "a", "b", "c"] {
        let actual: (String, String, String) = Connection::open(dir.path().join(name))?.query_row(
            "SELECT x.title, x.color, y.body FROM notes x, notes y WHERE x.id='x' AND y.id='y'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(
            actual,
            ("draft".into(), "blue".into(), "draft".into()),
            "{name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn new_epoch_with_the_same_head_cannot_inherit_pending_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = serve(router(&dir.path().join("old"))?).await?;
    let other = dir.path().join("new");
    let replaced = serve(router(&other)?).await?;
    let path = dir.path().join("a");
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    let mut b = Client::open(dir.path().join("b"), Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    write(&mut b, SEED)?;
    a.sync(&url, TOKEN).await?;
    b.sync(&replaced, TOKEN).await?;
    write(&mut a, "UPDATE notes SET title='private'")?;
    drop(a);
    assert!(Client::open(&path, Schema::notes(), "another").is_err());
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    assert!(a.sync(&replaced, TOKEN).await.is_err());
    assert_eq!(a.status()?.pending, 1);
    assert_eq!(title(&path)?, "private");
    assert_eq!(title(&other)?, "draft");
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 2);
    Ok(())
}

#[tokio::test]
async fn ack_followed_by_gapped_page_does_not_consume_the_outbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("server");
    let app = router(&db)?;
    let healthy = serve(app.clone()).await?;
    let faulty = serve(app.layer(middleware::map_response(
        |response: axum::response::Response| async move {
            let (parts, body) = response.into_parts();
            let bytes = body::to_bytes(body, 1024 * 1024).await.unwrap();
            if let Ok(mut page) = serde_json::from_slice::<Page>(&bytes)
                && let Some(first) = page.commits.first_mut()
            {
                first.seq += 1;
                return axum::response::IntoResponse::into_response(Json(page));
            }
            axum::response::Response::from_parts(parts, body::Body::from(bytes))
        },
    )))
    .await?;
    let path = dir.path().join("client");
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    assert!(a.sync(&faulty, TOKEN).await.is_err());
    assert_eq!(title(&db)?, "draft");
    assert_eq!((a.status()?.cursor, a.status()?.pending), (0, 1));
    drop(a);
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    let s = a.sync(&healthy, TOKEN).await?;
    assert_eq!((s.cursor, s.pending, s.conflicts), (1, 0, 0));
    assert_eq!(title(&path)?, "draft");
    Ok(())
}

#[tokio::test]
async fn custom_schema_combines_nullable_patches_and_immutable_events() -> Result<()> {
    use sqlite_sync::{Column, Table};

    let table = |append_only| Table {
        append_only,
        columns: [("value".into(), Column::NullableText)].into(),
    };
    let schema = Schema {
        tables: [
            ("items".into(), table(false)),
            ("events".into(), table(true)),
        ]
        .into(),
    };
    let dir = tempfile::tempdir()?;
    let server = Server::open(dir.path().join("server"), schema.clone(), "catalog", TOKEN)?;
    let url = serve(server.router()).await?;
    let path = dir.path().join("writer");
    let mut a = Client::open(&path, schema.clone(), "catalog")?;
    write(
        &mut a,
        "INSERT INTO items(id,value) VALUES('k',''); INSERT INTO events(id,value) VALUES('e','added')",
    )?;
    assert!(write(&mut a, "UPDATE items SET value='bad'; DELETE FROM events").is_err());
    assert_eq!(a.status()?.pending, 1);
    let value: String =
        Connection::open(&path)?.query_row("SELECT value FROM items", [], |r| r.get(0))?;
    assert_eq!(value, "");
    // SQL NULL and an empty string must remain distinguishable.
    write(
        &mut a,
        "UPDATE items SET value=NULL; INSERT INTO events(id,value) VALUES('f',NULL)",
    )?;
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 2);
    let reader = dir.path().join("reader");
    let mut b = Client::open(&reader, schema, "catalog")?;
    assert_eq!(b.sync(&url, TOKEN).await?.cursor, 2);
    for p in [path, reader, dir.path().join("server")] {
        let db = Connection::open(p)?;
        let values: (Option<String>, String, Option<String>) = db.query_row(
            "SELECT i.value,e.value,f.value FROM items i, events e, events f
             WHERE e.id='e' AND f.id='f'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(values, (None, "added".into(), None));
    }
    Ok(())
}

#[tokio::test]
async fn second_handle_can_edit_while_awaiting_the_commit_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = router(&dir.path().join("server"))?;
    let url = serve(app.clone()).await?;
    let path = dir.path().join("replica");
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    let mut b = Client::open(dir.path().join("other"), Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    a.sync(&url, TOKEN).await?;
    b.sync(&url, TOKEN).await?;
    write(&mut a, "UPDATE notes SET color='blue'")?;
    write(&mut b, "UPDATE notes SET body='remote'")?;
    b.sync(&url, TOKEN).await?;

    // Inject a real local write after the server commits but before A sees the receipt.
    let race = serve(app.layer(middleware::from_fn(
        move |req: axum::extract::Request, next: middleware::Next| {
            let path = path.clone();
            async move {
                let push = req.uri().path().ends_with("/push");
                let response = next.run(req).await;
                if push {
                    let mut writer = Client::open(&path, Schema::notes(), "notes").unwrap();
                    write(&mut writer, "UPDATE notes SET title='tail'").unwrap();
                }
                response
            }
        },
    )))
    .await?;
    let s = a.sync(&race, TOKEN).await?;
    assert_eq!((s.cursor, s.pending, s.conflicts), (3, 1, 0));
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 4);
    assert_eq!(b.sync(&url, TOKEN).await?.cursor, 4);
    let db = Connection::open(dir.path().join("other"))?;
    let merged: bool = db.query_row(
        "SELECT title='tail' AND color='blue' AND body='remote' FROM notes",
        [],
        |r| r.get(0),
    )?;
    assert!(merged);
    Ok(())
}

#[tokio::test]
async fn restored_backup_cannot_reuse_an_applied_sequence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let original = dir.path().join("original");
    let restored = dir.path().join("restored");
    let url = serve(router(&original)?).await?;
    let path = dir.path().join("a");
    let mut a = Client::open(&path, Schema::notes(), "notes")?;
    let mut b = Client::open(dir.path().join("b"), Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    a.sync(&url, TOKEN).await?;
    b.sync(&url, TOKEN).await?;
    Connection::open(&original)?.execute("VACUUM INTO ?", [restored.to_str().unwrap()])?;
    let fork = serve(router(&restored)?).await?;
    write(&mut a, "UPDATE notes SET title='published'")?;
    write(&mut b, "UPDATE notes SET title='restored'")?;
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 2);
    assert_eq!(b.sync(&fork, TOKEN).await?.cursor, 2);
    // Same epoch and same head, but commit 2 has been replaced.
    assert!(a.sync(&fork, TOKEN).await.is_err());
    write(&mut b, "UPDATE notes SET color='yellow'")?;
    b.sync(&fork, TOKEN).await?;
    // Divergence also has to be caught when the replacement is further ahead.
    assert!(a.sync(&fork, TOKEN).await.is_err());
    write(&mut a, "UPDATE notes SET body='pending'")?;
    assert!(a.sync(&fork, TOKEN).await.is_err());
    assert_eq!((a.status()?.cursor, a.status()?.pending), (2, 1));
    assert_eq!(title(&path)?, "published");
    assert_eq!(b.sync(&fork, TOKEN).await?.cursor, 3);
    assert_eq!(a.sync(&url, TOKEN).await?.cursor, 3);
    Ok(())
}

#[tokio::test]
async fn ddl_during_download_cannot_silently_transform_the_applied_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = router(&dir.path().join("server"))?;
    let url = serve(app.clone()).await?;
    let mut writer = Client::open(dir.path().join("a"), Schema::notes(), "notes")?;
    let path = dir.path().join("b");
    let mut reader = Client::open(&path, Schema::notes(), "notes")?;
    write(&mut writer, SEED)?;
    writer.sync(&url, TOKEN).await?;
    reader.sync(&url, TOKEN).await?;
    write(&mut writer, "UPDATE notes SET title='updated'")?;
    writer.sync(&url, TOKEN).await?;
    let file = path.clone();
    let race = serve(app.layer(middleware::from_fn(
        move |req: axum::extract::Request, next: middleware::Next| {
            let file = file.clone();
            async move {
                if req.uri().path().ends_with("/changes") {
                    Connection::open(file)
                        .unwrap()
                        .execute_batch(
                            "CREATE TRIGGER normalize AFTER UPDATE OF title ON notes
                         WHEN NEW.title!=upper(NEW.title)
                         BEGIN UPDATE notes SET title=upper(NEW.title) WHERE id=NEW.id; END;",
                        )
                        .unwrap();
                }
                next.run(req).await
            }
        },
    )))
    .await?;
    assert!(reader.sync(&race, TOKEN).await.is_err());
    assert_eq!(reader.status()?.cursor, 1);
    assert_eq!(title(&path)?, "draft");
    assert!(write(&mut reader, "UPDATE notes SET title='other'").is_err());
    assert!(Client::open(&path, Schema::notes(), "notes").is_err());
    Connection::open(&path)?.execute_batch("DROP TRIGGER normalize")?;
    let mut reopened = Client::open(&path, Schema::notes(), "notes")?;
    assert_eq!(reopened.sync(&url, TOKEN).await?.cursor, 2);
    assert_eq!(title(&path)?, "updated");
    Ok(())
}

#[tokio::test]
async fn interrupted_snapshot_resumes_across_restart_with_live_writes() -> Result<()> {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("server");
    let local = dir.path().join("reader");
    let app = router(&path)?;
    let normal = serve(app.clone()).await?;
    let mut a = Client::open(dir.path().join("a"), Schema::notes(), "notes")?;
    let mut b = Client::open(&local, Schema::notes(), "notes")?;
    let row = |i| {
        Ok((
            format!("{i:05}"),
            [
                ("body".into(), Some("🦀".into())),
                ("title".into(), Some("old".into())),
                ("color".into(), Some("red".into())),
            ]
            .into(),
        ))
    };
    assert_eq!(a.import("notes", (0..5000).map(row))?.batches, 5);
    a.sync(&normal, TOKEN).await?;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let intercept = |app: Router, drop_page: bool| {
        let log = requests.clone();
        app.layer(middleware::from_fn(
            move |req: axum::extract::Request, next: middleware::Next| {
                let log = log.clone();
                async move {
                    if req.uri().path().ends_with("/snapshot") {
                        let mut seen = log.lock().unwrap();
                        seen.push(req.uri().to_string());
                        if drop_page && seen.len() == 2 {
                            use axum::response::IntoResponse;
                            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                    }
                    next.run(req).await
                }
            },
        ))
    };
    let faulty = serve(intercept(app, true)).await?;
    assert!(b.reseed(&faulty, TOKEN).await.is_err());
    assert_eq!(b.status()?.cursor, 0);
    drop(b);
    let db = Connection::open(&local)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM _sync_download", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    drop(db);
    // Edits on both sides of the page boundary and multiple edits to one key.
    write(
        &mut a,
        "DELETE FROM notes WHERE id IN ('00001','03000'); UPDATE notes SET title='mid' WHERE id='04000'; INSERT INTO notes VALUES('09000','new','yellow','new')",
    )?;
    write(
        &mut a,
        "UPDATE notes SET title='final' WHERE id='04000'; INSERT INTO notes VALUES('03000','recreated','red','new')",
    )?;
    a.sync(&normal, TOKEN).await?;
    let resumed = serve(intercept(router(&path)?, false)).await?;
    let mut b = Client::open(&local, Schema::notes(), "notes")?;
    assert_eq!(b.reseed(&resumed, TOKEN).await?.cursor, 7);
    let seen = requests.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[1], seen[2]);
    let db = Connection::open(&local)?;
    db.execute("ATTACH ? AS origin", [path.to_str().unwrap()])?;
    for (a, b) in [("main", "origin"), ("origin", "main")] {
        let sql = format!("SELECT * FROM {a}.notes EXCEPT SELECT * FROM {b}.notes");
        assert!(!db.prepare(&sql)?.exists([])?);
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM _sync_download", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn expired_history_quarantines_unacknowledged_writes_only_on_explicit_recovery() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("server");
    let app = Server::with_retention(&path, Schema::notes(), "notes", TOKEN, 2)?.router();
    let normal = serve(app.clone()).await?;
    let lost = serve(app.layer(middleware::from_fn(
        |req: axum::extract::Request, next: middleware::Next| async move {
            let push = req.uri().path().ends_with("/push");
            let mut res = next.run(req).await;
            if push {
                *res.status_mut() = axum::http::StatusCode::SERVICE_UNAVAILABLE;
            }
            res
        },
    )))
    .await?;
    let local = dir.path().join("reader");
    let mut a = Client::open(dir.path().join("writer"), Schema::notes(), "notes")?;
    let mut b = Client::open(&local, Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    a.sync(&normal, TOKEN).await?;
    b.sync(&normal, TOKEN).await?;
    let op = write(&mut b, "UPDATE notes SET title='published'")?;
    assert!(b.sync(&lost, TOKEN).await.is_err());
    assert_eq!(title(&path)?, "published");
    let draft = write(&mut b, "UPDATE notes SET title='offline'")?;
    let frozen: String = Connection::open(&local)?.query_row(
        "SELECT frozen FROM _sync_outbox WHERE frozen IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    a.sync(&normal, TOKEN).await?;
    for i in 0..5 {
        write(&mut a, &format!("UPDATE notes SET body='{i}'"))?;
    }
    assert_eq!(a.sync(&normal, TOKEN).await?.cursor, 7);
    let db = Connection::open(&path)?;
    let counts:(i64,i64,i64)=db.query_row("SELECT (SELECT count(*) FROM _sync_commits),(SELECT count(*) FROM _sync_receipts),(SELECT count(*) FROM _sync_versions)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(counts, (3, 2, 1));
    let restored = serve(router(&path)?).await?; // increasing retention must not lower floor
    let status = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{restored}/v1/datasets/notes/push"))
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(frozen)
        .send()
        .await?
        .status();
    assert_eq!(status, 409);
    assert!(b.sync(&restored, TOKEN).await.is_err());
    assert_eq!(b.status()?.pending, 2);
    assert_eq!(title(&local)?, "offline");
    let status = b.reseed(&restored, TOKEN).await?;
    assert_eq!((status.cursor, status.pending, status.conflicts), (7, 0, 2));
    let conflicts = b.conflicts()?;
    assert_eq!(conflicts[0].op, op);
    assert!(conflicts[0].reason.contains("receipt"));
    assert_eq!(conflicts[1].op, draft);
    assert_eq!(
        conflicts[1].changes[0].after.as_ref().unwrap()["title"].as_deref(),
        Some("offline")
    );
    assert_eq!(title(&local)?, "published");
    assert_eq!(b.sync(&restored, TOKEN).await?.cursor, 7);
    Ok(())
}

#[test]
fn streaming_import_counts_json_escapes_and_rolls_back_late_failures() -> Result<()> {
    let mut client = Client::open(":memory:", Schema::notes(), "notes")?;
    let row = |id: usize| {
        Ok((
            id.to_string(),
            [
                ("body".into(), Some("\n\"".repeat(34000))),
                ("title".into(), Some("".into())),
                ("color".into(), Some("".into())),
            ]
            .into(),
        ))
    };
    assert!(
        client
            .import("notes", [0, 1, 2, 0].into_iter().map(row))
            .is_err()
    );
    assert_eq!(client.status()?.pending, 0);
    let report = client.import("notes", (0..4).map(row))?;
    assert_eq!((report.rows, report.batches), (4, 4));
    Ok(())
}

#[tokio::test]
async fn snapshot_rejects_corruption_and_never_overwrites_a_concurrent_edit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = router(&dir.path().join("server"))?;
    let normal = serve(app.clone()).await?;
    let mut a = Client::open(dir.path().join("a"), Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    a.sync(&normal, TOKEN).await?;
    let local = dir.path().join("b");
    let mut b = Client::open(&local, Schema::notes(), "notes")?;
    let corrupt = serve(app.clone().layer(middleware::map_response(
        |response: axum::response::Response| async move {
            let (parts, body) = response.into_parts();
            let bytes = body::to_bytes(body, 1024 * 1024).await.unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if value.get("checksum").is_some() {
                value["data"]["rows"][0][1]["title"] = "wrong".into();
            }
            axum::response::Response::from_parts(
                parts,
                body::Body::from(serde_json::to_vec(&value).unwrap()),
            )
        },
    )))
    .await?;
    assert!(
        b.reseed(&corrupt, TOKEN)
            .await
            .unwrap_err()
            .to_string()
            .contains("checksum")
    );
    assert_eq!(b.status()?.cursor, 0);
    let file = local.clone();
    let race = serve(app.layer(middleware::from_fn(
        move |req: axum::extract::Request, next: middleware::Next| {
            let file = file.clone();
            async move {
                if req.uri().path().ends_with("/snapshot") {
                    let mut other = Client::open(file, Schema::notes(), "notes").unwrap();
                    write(
                        &mut other,
                        "INSERT INTO notes VALUES('x','local','gray','unsent')",
                    )
                    .unwrap();
                }
                next.run(req).await
            }
        },
    )))
    .await?;
    assert!(
        b.reseed(&race, TOKEN)
            .await
            .unwrap_err()
            .to_string()
            .contains("concurrent")
    );
    assert_eq!(b.status()?.pending, 1);
    assert_eq!(title(&local)?, "unsent");
    Ok(())
}

#[tokio::test]
async fn unrelated_remote_writes_during_bulk_upload_do_not_replay_pending_inserts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = serve(router(&dir.path().join("server"))?).await?;
    let local = dir.path().join("a");
    let mut a = Client::open(&local, Schema::notes(), "notes")?;
    let mut b = Client::open(dir.path().join("b"), Schema::notes(), "notes")?;
    a.import(
        "notes",
        (0..2500).map(|i| {
            Ok((
                format!("row{i}"),
                [
                    ("body".into(), Some("body".into())),
                    ("title".into(), Some("a".into())),
                    ("color".into(), Some("white".into())),
                ]
                .into(),
            ))
        }),
    )?;
    write(&mut b, SEED)?;
    b.sync(&url, TOKEN).await?;
    let status = a.sync(&url, TOKEN).await?;
    assert_eq!((status.cursor, status.pending, status.conflicts), (4, 0, 0));
    assert_eq!(title(&local)?, "draft");
    assert_eq!(b.sync(&url, TOKEN).await?.cursor, 4);
    assert_eq!(
        Connection::open(local)?
            .query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0))?,
        2501
    );
    Ok(())
}

#[tokio::test]
async fn oldest_readable_client_can_publish_without_trimming_its_own_base() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("server");
    let url =
        serve(Server::with_retention(&path, Schema::notes(), "notes", TOKEN, 1)?.router()).await?;
    let mut a = Client::open(dir.path().join("a"), Schema::notes(), "notes")?;
    let mut b = Client::open(dir.path().join("b"), Schema::notes(), "notes")?;
    write(&mut a, SEED)?;
    a.sync(&url, TOKEN).await?;
    b.sync(&url, TOKEN).await?;
    write(&mut a, "UPDATE notes SET color='blue'")?;
    write(&mut b, "UPDATE notes SET title='published'")?;
    a.sync(&url, TOKEN).await?;
    let s = b.sync(&url, TOKEN).await?;
    assert_eq!((s.cursor, s.pending, s.conflicts), (3, 0, 0));
    assert_eq!(title(&path)?, "published");
    Ok(())
}
