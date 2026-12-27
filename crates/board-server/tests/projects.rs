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
fn create(board: &Board) -> Result<String> {
    let data = board.execute(&write(
        "/projects",
        json!({"name":"改版","instructions":"保护草稿"}),
    ))?;
    Ok(format!(
        "/projects/{}",
        data["project"]["id"].as_str().unwrap()
    ))
}

#[test]
fn private_principals_sharing_and_personal_pins() -> Result<()> {
    let b = Board::memory();
    let path = create(&b)?;
    let guest = |r: Request| r.as_user(GUEST, Some("one"));
    let share = |role: &str| {
        write(
            &format!("{path}/members"),
            json!({"principal":GUEST,"role":role}),
        )
    };
    let change = || write(&path, json!({"name":"updated"}));
    assert_eq!(b.execute(&guest(read(&path))).unwrap_err().status, 404);
    assert_eq!(
        b.execute(&guest(read("/projects?state=all")))?["projects"],
        json!([])
    );
    assert_eq!(
        b.execute(&read(&path).as_user(OWNER, Some("writer")))?["project"]["role"],
        "owner"
    );
    b.execute(&share("viewer"))?;
    assert_eq!(b.execute(&guest(change())).unwrap_err().status, 403);
    let pin = b.execute(&guest(write(&format!("{path}/pin"), json!({}))))?;
    assert_eq!(pin["project"]["version"], 2);
    assert_eq!(pin["project"]["pinned"], true);
    assert_eq!(b.execute(&read(&path))?["project"]["pinned"], false);
    b.execute(&share("editor"))?;
    assert_eq!(b.execute(&guest(change()))?["project"]["name"], "updated");
    assert_eq!(b.execute(&guest(share("remove"))).unwrap_err().status, 403);
    assert_eq!(
        b.execute(&guest(write(&format!("{path}/archive"), json!({}))))
            .unwrap_err()
            .status,
        403
    );
    b.execute(&share("remove"))?;
    assert_eq!(b.execute(&guest(read(&path))).unwrap_err().status, 404);
    b.execute(&share("viewer"))?;
    assert_eq!(b.execute(&guest(read(&path)))?["project"]["pinned"], false);
    let mut scoped = read(&path);
    scoped.headers["x-board-can"] = json!("team/=read,post");
    assert_eq!(b.execute(&scoped).unwrap_err().status, 403);
    let mut readonly = change();
    readonly.headers["x-board-can"] = json!("*=read");
    assert_eq!(b.execute(&readonly).unwrap_err().status, 403);
    assert_eq!(b.execute(&read("/events"))?["events"], json!([]));
    Ok(())
}

#[test]
fn references_follow_source_visibility_in_details_search_and_writes() -> Result<()> {
    let b = Board::memory();
    let root = b.execute(&write(
        "/messages",
        json!({"channel":"private","text":"secret-label"}),
    ))?;
    let id = &root["message"]["id"];
    let path = create(&b)?;
    let other = create(&b)?;
    let link = |path: &str| {
        write(
            &format!("{path}/resources"),
            json!({"kind":"thread","value":id}),
        )
    };
    let first = b.execute(&link(&path))?;
    let rid = first["resourceId"].as_str().unwrap();
    b.execute(&link(&other))?;
    assert_eq!(
        b.execute(&link(&path)).unwrap_err().code,
        "duplicate_resource"
    );
    assert_eq!(
        b.execute(&read("/projects?q=SECRET"))?["projects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    b.execute(&write(
        &format!("{path}/members"),
        json!({"principal":GUEST,"role":"editor"}),
    ))?;
    let restricted = |req: Request| {
        let mut req = req.as_user(GUEST, None);
        req.headers["x-board-can"] = json!("*=read,post;private=");
        req
    };
    for request in [read(&path), write(&path, json!({"description":"ok"}))] {
        let view = b.execute(&restricted(request))?;
        assert_eq!(
            view["project"]["resources"][0],
            json!({"id":rid,"kind":"unavailable","name":"","value":"","globs":[]})
        );
    }
    assert_eq!(
        b.execute(&restricted(read("/projects?q=secret")))?["projects"],
        json!([])
    );
    assert_eq!(
        b.execute(&restricted(link(&path))).unwrap_err().code,
        "source_not_found"
    );
    assert_eq!(
        b.execute(&write(
            &format!("{other}/resources/{rid}/remove"),
            json!({})
        ))
        .unwrap_err()
        .status,
        404
    );
    b.execute(&write(&format!("{path}/resources/{rid}/remove"), json!({})))?;
    assert_eq!(
        b.execute(&read(&other))?["project"]["resources"][0]["name"],
        "secret-label"
    );
    b.execute(&write(
        &format!("/messages/{}/delete", id.as_str().unwrap()),
        json!({}),
    ))?;
    assert_eq!(
        b.execute(&read(&other))?["project"]["resources"][0]["kind"],
        "unavailable"
    );
    Ok(())
}

#[test]
fn durable_versions_archive_and_restore_across_handles() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let a = Board::sqlite(dir.path())?;
    let b = Board::sqlite(dir.path())?;
    let path = create(&a)?;
    let add = write(
        &format!("{path}/resources"),
        json!({"kind":"rule","name":"测试","value":"先跑单测","globs":["src/**/*.rs"],"ifVersion":1}),
    );
    let resource = a.execute(&add)?;
    assert_eq!(b.execute(&add).unwrap_err().code, "project_conflict");
    assert_eq!(b.execute(&read(&path))?["project"], resource["project"]);
    let rid = resource["resourceId"].as_str().unwrap();
    let edit = write(
        &format!("{path}/resources/{rid}"),
        json!({"kind":"note","name":"更新","value":"ok","ifVersion":2}),
    );
    assert_eq!(b.execute(&edit)?["project"]["resources"][0]["id"], rid);
    b.execute(&write(&format!("{path}/archive"), json!({})))?;
    assert_eq!(a.execute(&read("/projects"))?["projects"], json!([]));
    assert_eq!(
        a.execute(&read("/projects?state=archived"))?["projects"][0]["archived"],
        true
    );
    assert_eq!(a.execute(&add).unwrap_err().code, "project_archived");
    drop((a, b));
    let board = Board::sqlite(dir.path())?;
    let restored = board.execute(&write(&format!("{path}/restore"), json!({"ifVersion":4})))?;
    assert_eq!(restored["project"]["version"], 5);
    assert_eq!(restored["project"]["resources"][0]["value"], "ok");
    assert_eq!(restored["project"]["instructions"], "保护草稿");
    Ok(())
}

#[test]
fn malformed_writes_leave_the_snapshot_intact() -> Result<()> {
    let b = Board::memory();
    let path = create(&b)?;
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
                .is_err()
        );
    }
    for body in [
        json!({"owner":GUEST}),
        json!({"name":"bad","instructions":false}),
        json!({"name":"  "}),
        json!({"name":"x","ifVersion":null}),
    ] {
        assert_eq!(b.execute(&write(&path, body)).unwrap_err().status, 400);
    }
    let view = b.execute(&read(&path))?;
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
    ))?;
    let path = create(&b)?;
    let add = write(
        &format!("{path}/resources"),
        json!({"name":"alias","kind":"attachment","value":file.id}),
    );
    let saved = b.execute(&add)?;
    let entry = &saved["project"]["resources"][0];
    assert_eq!(entry["customName"], "alias");
    assert_eq!(entry["sourceName"], "original.pdf");
    assert_eq!(
        b.execute(&read("/projects?q=original"))?["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    b.execute(&write(
        &format!("{path}/members"),
        json!({"principal":GUEST,"role":"editor"}),
    ))?;
    let scoped = |req: Request| {
        let mut r = req.as_user(GUEST, None);
        r.headers["x-board-can"] = json!("*=read,post;private=");
        r
    };
    for q in ["alias", "original", &file.id] {
        assert_eq!(
            b.execute(&scoped(read(&format!("/projects?q={q}"))))?["projects"],
            json!([])
        );
    }
    let view = b.execute(&scoped(read(&path)))?;
    assert_eq!(view["project"]["resources"][0]["kind"], "unavailable");
    assert!(!view.to_string().contains("original.pdf"));
    assert!(!view.to_string().contains("alias"));
    assert_eq!(b.execute(&scoped(add)).unwrap_err().status, 404);
    Ok(())
}

#[test]
fn move_checks_access_on_both_projects_and_the_live_source() -> Result<()> {
    let b = Board::memory();
    let from = create(&b)?;
    let to = create(&b)?;
    let message = b.execute(&write(
        "/messages",
        json!({"channel":"private","text":"report"}),
    ))?;
    let linked = b.execute(&write(
        &format!("{from}/resources"),
        json!({"kind":"thread","value":message["message"]["id"]}),
    ))?;
    let id = linked["resourceId"].as_str().unwrap();
    let transfer = write(
        &format!("{from}/resources/{id}/move"),
        json!({"destination":to.rsplit('/').next().unwrap()}),
    )
    .as_user(GUEST, None);
    let share = |p: &str, role: &str| {
        b.execute(&write(
            &format!("{p}/members"),
            json!({"principal":GUEST,"role":role}),
        ))
    };
    share(&from, "editor")?;
    assert_eq!(b.execute(&transfer).unwrap_err().status, 404);
    share(&to, "viewer")?;
    assert_eq!(b.execute(&transfer).unwrap_err().status, 403);
    share(&to, "editor")?;
    share(&from, "viewer")?;
    assert_eq!(b.execute(&transfer).unwrap_err().status, 403);
    share(&from, "editor")?;
    let mut scoped = transfer.clone();
    scoped.headers["x-board-can"] = json!("*=read,post;private=");
    assert_eq!(b.execute(&scoped).unwrap_err().code, "source_not_found");
    b.execute(&write(&format!("{to}/archive"), json!({})))?;
    assert_eq!(b.execute(&transfer).unwrap_err().code, "project_archived");
    assert_eq!(
        b.execute(&read(&from))?["project"]["resources"],
        linked["project"]["resources"]
    );
    assert_eq!(b.execute(&read(&to))?["project"]["resources"], json!([]));
    Ok(())
}
