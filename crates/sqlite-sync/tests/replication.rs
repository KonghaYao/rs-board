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
