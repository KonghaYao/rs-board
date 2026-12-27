//! Exercise the public Board boundary. No runtime, provider or worker is needed.
use board_core::{Request, Result};
use board_server::Board;
use serde_json::{Value, json};

const OWNER: &str = "local:user:one";
const GUEST: &str = "local:user:two";

fn write(path: &str, body: Value) -> Request {
    Request::new("POST", path)
        .as_user(OWNER, None)
        .with_body(body)
}
fn read(path: &str) -> Request {
    Request::new("GET", path).as_user(OWNER, None)
}
async fn create(board: &Board) -> Result<String> {
    let data = board
        .execute(&write(
            "/projects",
            json!({"name":"改版","instructions":"保护草稿"}),
        ))
        .await?;
    Ok(format!(
        "/projects/{}",
        data["project"]["id"].as_str().unwrap()
    ))
}

#[tokio::test]
async fn private_principals_sharing_and_personal_pins() -> Result<()> {
    let b = Board::memory();
    let path = create(&b).await?;
    let guest = |r: Request| r.as_user(GUEST, Some("one"));
    let share = |role: &str| {
        write(
            &format!("{path}/members"),
            json!({"principal":GUEST,"role":role}),
        )
    };
    let change = || write(&path, json!({"name":"updated"}));
    assert_eq!(
        b.execute(&guest(read(&path))).await.unwrap_err().status,
        404
    );
    assert_eq!(
        b.execute(&guest(read("/projects?state=all"))).await?["projects"],
        json!([])
    );
    assert_eq!(
        b.execute(&read(&path).as_user(OWNER, Some("writer")))
            .await?["project"]["role"],
        "owner"
    );
    b.execute(&share("viewer")).await?;
    assert_eq!(b.execute(&guest(change())).await.unwrap_err().status, 403);
    let pin = b
        .execute(&guest(write(&format!("{path}/pin"), json!({}))))
        .await?;
    assert_eq!(pin["project"]["version"], 2);
    assert_eq!(pin["project"]["pinned"], true);
    assert_eq!(b.execute(&read(&path)).await?["project"]["pinned"], false);
    b.execute(&share("editor")).await?;
    assert_eq!(
        b.execute(&guest(change())).await?["project"]["name"],
        "updated"
    );
    assert_eq!(
        b.execute(&guest(share("remove"))).await.unwrap_err().status,
        403
    );
    assert_eq!(
        b.execute(&guest(write(&format!("{path}/archive"), json!({}))))
            .await
            .unwrap_err()
            .status,
        403
    );
    b.execute(&share("remove")).await?;
    assert_eq!(
        b.execute(&guest(read(&path))).await.unwrap_err().status,
        404
    );
    b.execute(&share("viewer")).await?;
    assert_eq!(
        b.execute(&guest(read(&path))).await?["project"]["pinned"],
        false
    );
    let mut scoped = read(&path);
    scoped.headers["x-board-can"] = json!("team/=read,post");
    assert_eq!(b.execute(&scoped).await.unwrap_err().status, 403);
    let mut readonly = change();
    readonly.headers["x-board-can"] = json!("*=read");
    assert_eq!(b.execute(&readonly).await.unwrap_err().status, 403);
    assert_eq!(b.execute(&read("/events")).await?["events"], json!([]));
    Ok(())
}

#[tokio::test]
async fn references_follow_source_visibility_in_details_search_and_writes() -> Result<()> {
    let b = Board::memory();
    let root = b
        .execute(&write(
            "/messages",
            json!({"channel":"private","text":"secret-label"}),
        ))
        .await?;
    let id = &root["message"]["id"];
    let path = create(&b).await?;
    let other = create(&b).await?;
    let link = |path: &str| {
        write(
            &format!("{path}/resources"),
            json!({"kind":"thread","value":id}),
        )
    };
    let first = b.execute(&link(&path)).await?;
    let rid = first["resourceId"].as_str().unwrap();
    b.execute(&link(&other)).await?;
    assert_eq!(
        b.execute(&link(&path)).await.unwrap_err().code,
        "duplicate_resource"
    );
    assert_eq!(
        b.execute(&read("/projects?q=SECRET")).await?["projects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    b.execute(&write(
        &format!("{path}/members"),
        json!({"principal":GUEST,"role":"editor"}),
    ))
    .await?;
    let restricted = |req: Request| {
        let mut req = req.as_user(GUEST, None);
        req.headers["x-board-can"] = json!("*=read,post;private=");
        req
    };
    for request in [read(&path), write(&path, json!({"description":"ok"}))] {
        let view = b.execute(&restricted(request)).await?;
        assert_eq!(
            view["project"]["resources"][0],
            json!({"id":rid,"kind":"unavailable","name":"","value":"","globs":[]})
        );
    }
    assert_eq!(
        b.execute(&restricted(read("/projects?q=secret"))).await?["projects"],
        json!([])
    );
    assert_eq!(
        b.execute(&restricted(link(&path))).await.unwrap_err().code,
        "source_not_found"
    );
    assert_eq!(
        b.execute(&write(
            &format!("{other}/resources/{rid}/remove"),
            json!({})
        ))
        .await
        .unwrap_err()
        .status,
        404
    );
    b.execute(&write(&format!("{path}/resources/{rid}/remove"), json!({})))
        .await?;
    assert_eq!(
        b.execute(&read(&other)).await?["project"]["resources"][0]["name"],
        "secret-label"
    );
    b.execute(&write(
        &format!("/messages/{}/delete", id.as_str().unwrap()),
        json!({}),
    ))
    .await?;
    assert_eq!(
        b.execute(&read(&other)).await?["project"]["resources"][0]["kind"],
        "unavailable"
    );
    Ok(())
}

#[tokio::test]
async fn durable_versions_archive_and_restore_across_handles() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let a = Board::sqlite(dir.path()).await?;
    let b = Board::sqlite(dir.path()).await?;
    let path = create(&a).await?;
    let add = write(
        &format!("{path}/resources"),
        json!({"kind":"rule","name":"测试","value":"先跑单测","globs":["src/**/*.rs"],"ifVersion":1}),
    );
    let resource = a.execute(&add).await?;
    assert_eq!(b.execute(&add).await.unwrap_err().code, "project_conflict");
    assert_eq!(
        b.execute(&read(&path)).await?["project"],
        resource["project"]
    );
    let rid = resource["resourceId"].as_str().unwrap();
    let edit = write(
        &format!("{path}/resources/{rid}"),
        json!({"kind":"note","name":"更新","value":"ok","ifVersion":2}),
    );
    assert_eq!(
        b.execute(&edit).await?["project"]["resources"][0]["id"],
        rid
    );
    b.execute(&write(&format!("{path}/archive"), json!({})))
        .await?;
    assert_eq!(a.execute(&read("/projects")).await?["projects"], json!([]));
    assert_eq!(
        a.execute(&read("/projects?state=archived")).await?["projects"][0]["archived"],
        true
    );
    assert_eq!(a.execute(&add).await.unwrap_err().code, "project_archived");
    drop((a, b));
    let board = Board::sqlite(dir.path()).await?;
    let restored = board
        .execute(&write(&format!("{path}/restore"), json!({"ifVersion":4})))
        .await?;
    assert_eq!(restored["project"]["version"], 5);
    assert_eq!(restored["project"]["resources"][0]["value"], "ok");
    assert_eq!(restored["project"]["instructions"], "保护草稿");
    Ok(())
}

#[tokio::test]
async fn competing_project_edits_commit_exactly_one_version_across_sqlite_pools()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let a = Board::sqlite(dir.path()).await?;
    let b = Board::sqlite(dir.path()).await?;
    let path = create(&a).await?;
    let edit = |name: &str| write(&path, json!({"name":name, "ifVersion":1}));
    let left = edit("first");
    let right = edit("second");
    let result = tokio::join!(a.execute(&left), b.execute(&right));
    let (saved, refused) = match result {
        (Ok(saved), Err(err)) | (Err(err), Ok(saved)) => (saved, err),
        other => panic!("expected exactly one committed edit: {other:?}"),
    };
    assert_eq!(refused.status, 409);
    assert_eq!(refused.code, "project_conflict");
    assert_eq!(saved["project"]["version"], 2);
    for board in [&a, &b] {
        assert_eq!(
            board.execute(&read(&path)).await?["project"],
            saved["project"]
        );
    }
    Ok(())
}

#[tokio::test]
async fn malformed_writes_leave_the_snapshot_intact() -> Result<()> {
    let b = Board::memory();
    let path = create(&b).await?;
    for body in [
        json!({"kind":"note","name":"empty","value":" "}),
        json!({"kind":"rule","value":"no title"}),
        json!({"kind":"rule","value":"x","name":"rule","globs":[""]}),
        json!({"kind":"link","value":"javascript:alert(1)","name":"bad"}),
        json!({"kind":"link","value":"https://user:pass@example.org","name":"bad"}),
        json!({"kind":"attachment","value":"missing"}),
        json!({"kind":"unavailable","name":"x","value":"x"}),
        json!({"kind":"thread","value":"missing"}),
        json!({"kind":"note","value":"x".repeat(256*1024+1),"name":"large"}),
    ] {
        assert!(
            b.execute(&write(&format!("{path}/resources"), body))
                .await
                .is_err()
        );
    }
    for body in [
        json!({"owner":GUEST}),
        json!({"name":"bad","instructions":false}),
        json!({"name":"  "}),
        json!({"name":"x","ifVersion":null}),
    ] {
        assert_eq!(
            b.execute(&write(&path, body)).await.unwrap_err().status,
            400
        );
    }
    let view = b.execute(&read(&path)).await?;
    assert_eq!(view["project"]["name"], "改版");
    assert_eq!(view["project"]["version"], 1);
    assert_eq!(view["project"]["resources"], json!([]));
    Ok(())
}

#[tokio::test]
async fn file_aliases_and_search_respect_live_attachment_permissions() -> Result<()> {
    let b = Board::memory();
    let file = b
        .upload(&read("/").by, "original.pdf", "application/pdf", vec![1, 2])
        .await?;
    b.execute(&write(
        "/messages",
        json!({"channel":"private","text":"report","attachments":[file.id]}),
    ))
    .await?;
    let path = create(&b).await?;
    let add = write(
        &format!("{path}/resources"),
        json!({"name":"alias","kind":"attachment","value":file.id}),
    );
    let saved = b.execute(&add).await?;
    let entry = &saved["project"]["resources"][0];
    assert_eq!(entry["customName"], "alias");
    assert_eq!(entry["sourceName"], "original.pdf");
    assert_eq!(
        b.execute(&read("/projects?q=original")).await?["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    b.execute(&write(
        &format!("{path}/members"),
        json!({"principal":GUEST,"role":"editor"}),
    ))
    .await?;
    let scoped = |req: Request| {
        let mut r = req.as_user(GUEST, None);
        r.headers["x-board-can"] = json!("*=read,post;private=");
        r
    };
    for q in ["alias", "original", &file.id] {
        assert_eq!(
            b.execute(&scoped(read(&format!("/projects?q={q}"))))
                .await?["projects"],
            json!([])
        );
    }
    let view = b.execute(&scoped(read(&path))).await?;
    assert_eq!(view["project"]["resources"][0]["kind"], "unavailable");
    assert!(!view.to_string().contains("original.pdf"));
    assert!(!view.to_string().contains("alias"));
    assert_eq!(b.execute(&scoped(add)).await.unwrap_err().status, 404);
    Ok(())
}

#[tokio::test]
async fn move_checks_access_on_both_projects_and_the_live_source() -> Result<()> {
    let b = Board::memory();
    let from = create(&b).await?;
    let to = create(&b).await?;
    let message = b
        .execute(&write(
            "/messages",
            json!({"channel":"private","text":"report"}),
        ))
        .await?;
    let linked = b
        .execute(&write(
            &format!("{from}/resources"),
            json!({"kind":"thread","value":message["message"]["id"]}),
        ))
        .await?;
    let id = linked["resourceId"].as_str().unwrap();
    let transfer = write(
        &format!("{from}/resources/{id}/move"),
        json!({"destination":to.rsplit('/').next().unwrap()}),
    )
    .as_user(GUEST, None);
    let share = async |p: &str, role: &str| {
        b.execute(&write(
            &format!("{p}/members"),
            json!({"principal":GUEST,"role":role}),
        ))
        .await
    };
    share(&from, "editor").await?;
    assert_eq!(b.execute(&transfer).await.unwrap_err().status, 404);
    share(&to, "viewer").await?;
    assert_eq!(b.execute(&transfer).await.unwrap_err().status, 403);
    share(&to, "editor").await?;
    share(&from, "viewer").await?;
    assert_eq!(b.execute(&transfer).await.unwrap_err().status, 403);
    share(&from, "editor").await?;
    let mut scoped = transfer.clone();
    scoped.headers["x-board-can"] = json!("*=read,post;private=");
    assert_eq!(
        b.execute(&scoped).await.unwrap_err().code,
        "source_not_found"
    );
    b.execute(&write(&format!("{to}/archive"), json!({})))
        .await?;
    assert_eq!(
        b.execute(&transfer).await.unwrap_err().code,
        "project_archived"
    );
    assert_eq!(
        b.execute(&read(&from)).await?["project"]["resources"],
        linked["project"]["resources"]
    );
    assert_eq!(
        b.execute(&read(&to)).await?["project"]["resources"],
        json!([])
    );
    Ok(())
}
