#![cfg(feature = "standalone")]
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

struct Peer {
    child: Child,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl Peer {
    async fn start(dir: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vb"))
            .args(["mcp", "--stdio", "--profile", "peri", "--dir"])
            .arg(dir)
            .env("BOARD_URL", "http://127.0.0.1:1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut peer = Self { child, stdout };
        peer.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
        }})).await;
        let info = peer.recv(1).await;
        assert_eq!(info["serverInfo"]["name"], "rs-board");
        peer.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        peer
    }
    async fn send(&mut self, v: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        input.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    async fn recv(&mut self, id: u64) -> Value {
        let line = timeout(Duration::from_secs(10), self.stdout.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
    async fn request(&mut self, id: u64, name: &str, args: Value) {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).await;
    }
    async fn call(&mut self, name: &str, args: Value) -> Value {
        self.request(2, name, args).await;
        let r = self.recv(2).await;
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            serde_json::from_str::<Value>(r["content"][0]["text"].as_str().unwrap()).unwrap(),
            r["structuredContent"]
        );
        r["structuredContent"].clone()
    }
    async fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(
            timeout(Duration::from_secs(5), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
async fn native_mcp_two_processes_resume_and_fence() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, mut b) = tokio::join!(Peer::start(dir.path()), Peer::start(dir.path()));
    a.send(json!({"jsonrpc":"2.0","id":6,"method":"tools/list"}))
        .await;
    let tools = a.recv(6).await;
    assert_eq!(tools["tools"].as_array().unwrap().len(), 19);
    let task = a
        .call(
            "task_create",
            json!({"channel":"work","text":"test","assignee":"peri"}),
        )
        .await;
    let claim = json!({"channel":"work","leaseSeconds":60});
    let (first, second) = tokio::join!(
        a.call("task_claim_ready", claim.clone()),
        b.call("task_claim_ready", claim)
    );
    assert_ne!(first["task"].is_null(), second["task"].is_null());
    let grant = if first["task"].is_null() {
        second
    } else {
        first
    };
    assert_eq!(grant["task"]["id"], task["task"]["id"]);
    a.close().await;
    b.close().await;
    let mut c = Peer::start(dir.path()).await;
    let auth = json!({"proof":grant["proof"]});
    let renewed = c.call("task_renew", auth.clone()).await;
    assert_eq!(renewed["task"]["id"], task["task"]["id"]);
    c.call(
        "task_complete",
        json!({"proof":renewed["proof"],"result":"done"}),
    )
    .await;
    c.request(3, "task_release", auth).await;
    assert_eq!(c.recv(3).await["isError"], true);
    let page = c
        .call("tasks", json!({"channel":"work","state":"all"}))
        .await;
    assert_eq!(page["tasks"][0]["message"]["task"]["result"], "done");
    assert!(!page.to_string().contains(grant["proof"].as_str().unwrap()));
    c.close().await;
}

#[tokio::test]
async fn wait_is_multiplexed_and_observes_foreign_writes() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Peer::start(dir.path()).await;
    let mut b = Peer::start(dir.path()).await;
    a.request(10, "wait", json!({"after":"0","waitMs":30000}))
        .await;
    let empty = a.call("channels", json!({})).await;
    assert_eq!(empty["cursor"], "0");
    b.call("post", json!({"channel":"work","text":"wake"}))
        .await;
    let event = a.recv(10).await;
    assert!(
        !event["structuredContent"]["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    a.request(
        11,
        "wait",
        json!({"after":event["structuredContent"]["cursor"],"waitMs":30000}),
    )
    .await;
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn retries_and_review_survive_cold_starts_on_one_sqlite_thread() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Peer::start(dir.path()).await;
    let task = a
        .call(
            "task_create",
            json!({"channel":"work","text":"fix","assignee":"peri"}),
        )
        .await;
    let id = &task["task"]["id"];
    let first = a.call("task_claim", json!({"id":id})).await;
    a.call(
        "task_fail",
        json!({"proof":first["proof"],"reason":"broken test"}),
    )
    .await;
    a.close().await;

    let mut b = Peer::start(dir.path()).await;
    b.call("task_update", json!({"id":id,"action":"reopen"}))
        .await;
    let second = b.call("task_claim_ready", json!({"channel":"work"})).await;
    assert_eq!(second["task"]["id"], *id);
    assert_eq!(second["task"]["task"]["retryReason"], "broken test");
    assert_eq!(second["task"]["task"]["epoch"], 2);
    b.call(
        "task_complete",
        json!({"proof":second["proof"],"result":"artifact-v2"}),
    )
    .await;
    b.call("reply", json!({"re":id,"text":"review report"}))
        .await;
    let revise = json!({"id":id,"action":"revise","epoch":2,"reason":"missing migration"});
    b.call("task_update", revise.clone()).await;
    b.close().await;

    let mut c = Peer::start(dir.path()).await;
    let third = c.call("task_claim_ready", json!({"channel":"work"})).await;
    assert_eq!(third["task"]["id"], *id);
    let task = &third["task"]["task"];
    assert_eq!(task["revisionReason"], "missing migration");
    assert_eq!(task["epoch"], 3);
    assert!(task["retryReason"].is_null() && task["result"].is_null());
    c.request(3, "task_update", revise.clone()).await;
    assert_eq!(c.recv(3).await["isError"], true);
    c.request(
        4,
        "task_complete",
        json!({"proof":second["proof"],"result":"stale"}),
    )
    .await;
    assert_eq!(c.recv(4).await["isError"], true);
    let done = c
        .call(
            "task_complete",
            json!({"proof":third["proof"],"result":"artifact-v3"}),
        )
        .await;
    assert!(done["task"]["task"]["revisionReason"].is_null());
    c.request(5, "task_update", revise).await;
    assert_eq!(c.recv(5).await["isError"], true);
    let history = c
        .call("activity", json!({"channel":"work","id":id,"limit":3}))
        .await;
    let events = &history["events"];
    assert_eq!(events[0]["payload"]["result"], "artifact-v3");
    assert_eq!(events[2]["type"], "task.revised");
    assert_eq!(events[2]["payload"]["reason"], "missing migration");
    assert_eq!(events[2]["payload"]["previousResult"], "artifact-v2");
    let older = c
        .call(
            "activity",
            json!({"channel":"work","id":id,"before":history["older"]}),
        )
        .await;
    assert_eq!(older["events"][0]["message"]["text"], "review report");
    assert_eq!(older["events"][0]["payload"]["thread"], *id);
    assert_ne!(older["events"][0]["payload"]["id"], *id);
    assert_eq!(older["events"][1]["payload"]["result"], "artifact-v2");
    assert!(older["older"].is_null());
    for page in [older, history] {
        assert!(!page.to_string().contains("\"token\""));
        assert!(!page.to_string().contains("\"proof\""));
    }
    c.close().await;
}

#[tokio::test]
async fn invalid_arguments_are_structured_tool_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Peer::start(dir.path()).await;
    for (id, name, args, needle) in [
        (
            20,
            "post",
            json!({"channel":"work","text":"hi","profile":"other"}),
            "profile",
        ),
        (
            21,
            "read",
            json!({"id":"1/sync"}),
            "expected a numeric message id",
        ),
        (
            22,
            "task_update",
            json!({"id":"1","action":"revise","reason":"fix"}),
            "action arguments do not match",
        ),
        (
            23,
            "events",
            json!({"after":"0","waitMs":30001}),
            "between 0 and 30000",
        ),
    ] {
        a.request(id, name, args).await;
        let response = a.recv(id).await;
        assert_eq!(response["isError"], true, "{response}");
        assert_eq!(
            response["structuredContent"]["code"], "invalid_arguments",
            "{response}"
        );
        assert!(
            response["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains(needle),
            "{response}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap())
                .unwrap(),
            response["structuredContent"]
        );
    }
    let channels = a.call("channels", json!({})).await;
    assert_eq!(channels["cursor"], "0");
    a.close().await;
}
