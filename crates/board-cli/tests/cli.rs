#![cfg(feature = "standalone")]
//! Cross-process tests using the actual vb binary, ephemeral storage, and
//! isolated credentials. These need no external board, terminal, or browser.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Output, Stdio},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_vb");
fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("HOME", dir)
        .env("USERPROFILE", dir)
        .env_remove("BOARD_URL")
        .env_remove("BOARD_TOKEN")
        .env_remove("BOARD_PROFILE")
        .env_remove("BOARD_AVATAR")
        .env_remove("BOARD_DATABASE_URL")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::null());
    cmd
}
struct Board {
    child: Child,
    url: String,
    home: TempDir,
}
impl Drop for Board {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Board {
    fn start() -> Self {
        let home = tempfile::Builder::new()
            .prefix("vb 测试 ")
            .tempdir()
            .unwrap();
        let mut child = cli(home.path())
            .args(["serve", "--no-inspect", "--memory", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = child.stdout.take().unwrap();
        let mut board = Self {
            child,
            url: String::new(),
            home,
        };
        let mut lines = BufReader::new(stream).lines();
        let first = lines.next().unwrap().unwrap();
        board.url = first
            .split_whitespace()
            .find(|s| s.starts_with("http://"))
            .unwrap()
            .into();
        assert!(
            lines
                .next()
                .unwrap()
                .unwrap()
                .contains(&format!("BOARD_URL={}", board.url))
        );
        board
    }
    fn run(&self, args: &[&str]) -> Output {
        cli(self.home.path())
            .env("BOARD_URL", &self.url)
            .args(args)
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let out = self.run(&argv);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn failure(&self, args: &[&str], code: i32) -> Value {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let out = self.run(&argv);
        assert!(out.stdout.is_empty());
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        serde_json::from_slice(&out.stderr).unwrap()
    }
}

#[test]
fn clap_diagnostics_keep_the_machine_contract() {
    let home = tempfile::tempdir().unwrap();
    let migrated = cli(home.path())
        .args(["--json", "inbox", "slack", "dev", "-n10", "--as=robot"])
        .output()
        .unwrap();
    assert_eq!(migrated.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&migrated.stderr).unwrap();
    assert_eq!(
        doc["next"][0]["argv"],
        json!([
            "vb", "sources", "slack", "events", "dev", "--limit", "10", "--as", "robot"
        ])
    );
    for (argv, reason, message) in [
        ("raed", "unknown_command", "Did you mean read?"),
        ("read --lmit 3", "unknown_option", "Did you mean --limit?"),
        ("tasks claim", "missing_arguments", "Missing"),
        (
            "read --json=false",
            "invalid_arguments",
            "--json takes no value",
        ),
        ("read --as", "invalid_arguments", "--as needs a value"),
        (
            "--claim delete tasks 1",
            "invalid_arguments",
            "Put --claim after tasks.",
        ),
    ] {
        let out = cli(home.path())
            .arg("--json")
            .args(argv.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{argv}");
        assert!(out.stdout.is_empty());
        let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(doc["status"], "error");
        assert_eq!(doc["reason"], reason, "{argv}: {doc}");
        assert!(
            doc["message"].as_str().unwrap().contains(message),
            "{argv}: {doc}"
        );
        if reason != "invalid_arguments" {
            assert_eq!(doc["next"][0]["argv"][0], "vb");
        }
    }
}

#[test]
fn completions_are_local_and_hidden() {
    let home = tempfile::tempdir().unwrap();
    let overview = cli(home.path()).arg("--help").output().unwrap();
    assert!(
        !String::from_utf8(overview.stdout)
            .unwrap()
            .contains("completions")
    );
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let out = cli(home.path())
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let script = String::from_utf8(out.stdout).unwrap();
        assert!(script.contains("vb") && script.contains("read"), "{shell}");
    }
}

#[test]
fn local_identity_and_profiles() {
    let b = Board::start();
    let who = b.json(&["whoami"]);
    assert!(who["actor"].as_str().unwrap().starts_with("local:user:"));
    assert_eq!(who["board"], b.url);
    assert_eq!(who["source"], "vb serve");
    let person = b.json(&["--as", "agent/42", "whoami"]);
    assert_eq!(person["principal"], who["principal"]);
    assert_eq!(person["profile"], "agent/42");
    assert_ne!(person["actor"], who["actor"]);
    let err = b.failure(&["whoami", "--avatar", "https://example.org/a"], 2);
    assert_eq!(err["reason"], "invalid_arguments");
}

#[test]
fn cli_recovers_from_ambiguous_or_misspelled_commands() {
    let dir = tempfile::tempdir().unwrap();
    let misuse = |args: &[&str]| {
        let out = cli(dir.path()).arg("--json").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        serde_json::from_slice::<Value>(&out.stderr).unwrap()
    };
    let typo = misuse(&["raed", "dev"]);
    assert_eq!(typo["reason"], "unknown_command");
    assert_eq!(typo["next"][0]["argv"], json!(["vb", "--help"]));
    assert!(
        typo["message"]
            .as_str()
            .unwrap()
            .contains("Did you mean read?")
    );
    for (word, expected) in [
        ("claim", json!(["vb", "tasks", "claim", "<ID>"])),
        ("mentions", json!(["vb", "read", "--mentions"])),
        (
            "find",
            json!(["vb", "read", "<CHANNEL>", "--text", "<PHRASE>"]),
        ),
    ] {
        assert_eq!(misuse(&[word])["next"][0]["argv"], expected);
    }
    let bad = misuse(&["read", "dev", "--labl"]);
    assert_eq!(bad["reason"], "unknown_option");
    let no_url = misuse(&["post", "dev", "--", "-1"]);
    assert_eq!(no_url["status"], "action_required");
    assert_eq!(
        no_url["next"][1]["argv"],
        json!(["vb", "--json", "post", "dev", "--url", "<URL>", "--", "-1"])
    );
    let dropped = misuse(&["reply", "1", "hello", "owner=ada"]);
    assert!(dropped["message"].as_str().unwrap().contains("--label"));
    assert_eq!(
        misuse(&["tasks", "run", "1"])["reason"],
        "missing_arguments"
    );
    assert_eq!(
        misuse(&["serve", "--allow-host", "https://board.invalid/"])["reason"],
        "invalid_arguments"
    );
}

#[test]
fn conditional_mutations_and_paging() {
    let b = Board::start();
    let posted = b.json(&["post", "dev", "draft", "--idempotency-key", "retry-1"]);
    let id = posted["message"]["id"].as_str().unwrap();
    assert_eq!(
        b.json(&["post", "dev", "draft", "--idempotency-key", "retry-1"])["message"]["id"],
        id
    );
    b.json(&["reply", id, "ok", "--after", id]);
    let outdated = b.failure(&["reply", id, "stale", "--after", id], 1);
    assert_eq!(outdated["reason"], "newer_message");
    assert_eq!(
        outdated["next"][0]["argv"],
        json!(["vb", "read", id, "--after", id])
    );
    b.json(&["label", id, "owner=ada", "--if-unset", "owner"]);
    let taken = b.failure(&["label", id, "owner=bob", "--if-unset", "owner"], 1);
    assert_eq!(taken["reason"], "label_conflict");
    b.json(&["post", "dev", "second"]);
    let page = b.json(&["read", "dev", "--limit", "1"]);
    assert_eq!(page["threads"].as_array().unwrap().len(), 1);
    let thread = b.json(&["read", id]);
    assert_eq!(thread["message"]["labels"]["owner"], "ada");
    assert_eq!(thread["replies"].as_array().unwrap().len(), 1);
}

#[test]
fn attachment_round_trip_preserves_binary_and_local_names() {
    let b = Board::start();
    let bytes: Vec<_> = (0..=255u8).collect();
    fs::write(b.home.path().join("payload.bin"), &bytes).unwrap();
    let root = b.json(&["post", "logs", "binary", "--attach", "payload.bin"]);
    let file = root["message"]["attachments"][0]["id"].as_str().unwrap();
    let out = b.run(&["download", file, "-"]);
    assert!(out.status.success());
    assert_eq!(out.stdout, bytes);
    fs::write(b.home.path().join("payload.bin"), b"local change").unwrap();
    assert_eq!(b.failure(&["download", file], 2)["reason"], "file_exists");
    assert_eq!(
        fs::read(b.home.path().join("payload.bin")).unwrap(),
        b"local change"
    );
    b.json(&["download", file, "copy.bin"]);
    assert_eq!(fs::read(b.home.path().join("copy.bin")).unwrap(), bytes);
}

#[test]
fn task_proof_is_local_and_scoped_to_the_profile() {
    let b = Board::start();
    let create = b.json(&["tasks", "create", "queue", "build"]);
    let task = create["task"]["id"].as_str().unwrap();
    let claim = b.json(&["--as", "builder", "tasks", "claim", task]);
    assert!(claim["claim"].get("token").is_none());
    assert!(
        !b.run(&["tasks", "complete", task, "wrong"])
            .status
            .success()
    );
    b.json(&["tasks", "renew", task, "--as", "builder"]);
    b.json(&["tasks", "complete", task, "ready", "--as", "builder"]);
    let current = b.json(&["read", task]);
    assert_eq!(current["message"]["task"]["state"], "completed");
    assert_eq!(current["message"]["task"]["result"], "ready");
}

#[test]
fn task_run_redirects_child_output_and_settles_the_claim() {
    let b = Board::start();
    let create = b.json(&["tasks", "create", "queue", "run"]);
    let task = create["task"]["id"].as_str().unwrap();
    let run = b.run(&[
        "tasks",
        "run",
        task,
        "--result",
        "done",
        "--json",
        "--",
        BIN,
        "--version",
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stderr).contains(env!("CARGO_PKG_VERSION")));
    let completed: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(completed["task"]["task"]["state"], "completed");
    let second = b.json(&["tasks", "create", "queue", "run again"]);
    let id = second["task"]["id"].as_str().unwrap();
    let missing = b.run(&["tasks", "run", id, "--", "./no-such-program"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(b.json(&["read", id])["message"]["task"]["state"], "ready");
}

use board_cli::{MemoryClaims, Session, VbOptions, vb};
use std::sync::{Arc, Mutex};
use std::time::Duration;

impl Board {
    fn session(&self) -> Session {
        let path = fs::read_dir(self.home.path().join("config/board/local"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let credential: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(credential["url"], self.url);
        let handle = board_client::Board::new(
            &self.url,
            Some(credential["token"].as_str().unwrap().into()),
        )
        .unwrap();
        Session::new(handle)
    }
}

#[tokio::test]
async fn embedded_calls_use_the_handle_and_capture_the_same_output() {
    let board = Board::start();
    let session = board.session();
    let posted = vb(
        &session,
        ["post", "dev", "a task", "--as", "reader"],
        VbOptions::default(),
    )
    .await;
    assert_eq!(posted.code, 0, "{}", posted.stderr);
    let id = posted.text();
    let reply = session
        .vb(
            ["reply", id.trim(), "-"],
            VbOptions {
                stdin: Some("answer\n".into()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(reply.code, 0, "{}", reply.stderr);
    let read = session
        .vb(["read", id.trim(), "--json"], VbOptions::default())
        .await;
    let data: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(data["message"]["by"]["profile"], "reader");
    assert_eq!(data["replies"][0]["text"], "answer");
    let invalid = session.vb(["raed", "--json"], Default::default()).await;
    assert_eq!(invalid.code, 2);
    assert!(invalid.stdout.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&invalid.stderr).unwrap()["reason"],
        "unknown_command"
    );
}

#[tokio::test]
async fn embedded_host_controls_commands_and_files() {
    let board = Board::start();
    let session = board.session();
    for argv in [
        vec!["rm", "1"],
        vec!["-an", "1", "delete", "1"],
        vec!["del", "1"],
    ] {
        let out = session
            .vb(
                argv,
                VbOptions {
                    refuse: vec!["delete".into()],
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(out.code, 2);
        assert_eq!(out.stderr, "error: delete isn't available here.\n")
    }
    for argv in [
        vec!["serve"],
        vec!["hooks"],
        vec!["inspect"],
        vec!["read", "--url", "https://elsewhere.invalid"],
        vec!["tasks", "run", "2", "--", "not-a-command"],
        vec!["wait"],
    ] {
        assert_eq!(session.vb(argv, Default::default()).await.code, 2)
    }
    let absent = session
        .vb(["post", "files", "--file", "notes.txt"], Default::default())
        .await;
    assert!(absent.stderr.contains("can't read files here"));
    let saved = Arc::new(Mutex::new(Vec::new()));
    let copy = saved.clone();
    let options = VbOptions {
        read_file: Some(Arc::new(|path| {
            Box::pin(async move {
                match path {
                    "notes.txt" => Ok(b"from virtual files\n".to_vec()),
                    "proof.bin" => Ok(vec![0, 255, 123]),
                    _ => Err(std::io::ErrorKind::NotFound.into()),
                }
            })
        })),
        write_file: Some(Arc::new(move |path, bytes, exclusive| {
            let copy = copy.clone();
            let path = path.to_string();
            let bytes = bytes.to_vec();
            Box::pin(async move {
                copy.lock().unwrap().push((path, bytes, exclusive));
                Ok(())
            })
        })),
        ..Default::default()
    };
    let post = session
        .vb(
            [
                "post",
                "files",
                "--file",
                "notes.txt",
                "--attach",
                "proof.bin",
                "--json",
            ],
            options.clone(),
        )
        .await;
    assert_eq!(post.code, 0, "{}", post.stderr);
    let doc: Value = serde_json::from_slice(&post.stdout).unwrap();
    assert_eq!(doc["message"]["text"], "from virtual files");
    let file = doc["message"]["attachments"][0]["id"].as_str().unwrap();
    let binary = session
        .vb(["download", file, "-"], Default::default())
        .await;
    assert_eq!(binary.stdout, vec![0, 255, 123]);
    assert_eq!(
        session.vb(["download", file], options.clone()).await.code,
        0
    );
    assert_eq!(
        session
            .vb(["download", file, "copy.bin"], options)
            .await
            .code,
        0
    );
    let values = saved.lock().unwrap();
    assert_eq!(
        values[0],
        ("proof.bin".to_string(), vec![0, 255, 123], true)
    );
    assert_eq!(
        values[1],
        ("copy.bin".to_string(), vec![0, 255, 123], false)
    );
}

#[tokio::test]
async fn embedded_claims_are_private_to_a_session_or_shared_explicitly() {
    let board = Board::start();
    let session = board.session();
    let other = board.session();
    let create = || {
        board.json(&["tasks", "create", "work", "review"])["task"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let first = create();
    let claim = session
        .vb(["tasks", "claim", &first, "--json"], Default::default())
        .await;
    assert_eq!(claim.code, 0, "{}", claim.stderr);
    assert!(!claim.text().contains("token"));
    let command = ["tasks", "complete", &first, "done"];
    assert_eq!(other.vb(command, Default::default()).await.code, 1);
    assert_eq!(session.vb(command, Default::default()).await.code, 0);

    let second = create();
    let options = VbOptions {
        claims: Some(Arc::new(MemoryClaims::default())),
        ..Default::default()
    };
    assert_eq!(
        session
            .vb(["tasks", "claim", &second], options.clone())
            .await
            .code,
        0
    );
    assert_eq!(
        other.vb(["tasks", "release", &second], options).await.code,
        0
    );

    let options = VbOptions {
        claim_token: Some("a".repeat(43)),
        ..Default::default()
    };
    let claim = session
        .vb(["tasks", "claim", &second, "--json"], options.clone())
        .await;
    assert_eq!(claim.code, 0, "{}", claim.stderr);
    assert!(!claim.text().contains("aaaaaaaaa"));
    let settle = other
        .vb(["tasks", "complete", &second, "finished"], options)
        .await;
    assert_eq!(settle.code, 0, "{}", settle.stderr);
}

#[tokio::test]
async fn embedded_cancellation_drops_the_pending_request_and_releases_the_queue() {
    let board = Board::start();
    let session = board.session();
    let (stop, signal) = tokio::sync::watch::channel(false);
    let monitor = session.vb(
        ["wait", "dev"],
        VbOptions {
            signal: Some(signal),
            ..Default::default()
        },
    );
    let follow = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let queued = session
            .vb(
                ["post", "dev", "never posted"],
                VbOptions {
                    timeout: Some(Duration::from_millis(20)),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(queued.code, 1);
        assert!(queued.stderr.contains("Timed out before it could post"));
        stop.send(true).unwrap();
        session.vb(["channels", "--json"], Default::default()).await
    };
    let (ended, list) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(monitor, follow)
    })
    .await
    .unwrap();
    assert_eq!(ended, board_cli::VbResult::default());
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout).unwrap()["channels"],
        json!([])
    );
}

#[test]
fn attachment_paths_and_child_arguments_can_contain_spaces_and_unicode() {
    let b = Board::start();
    let dir = b.home.path().join("构建 输出");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("test 表格.bin");
    let data = [0, 1, 2, 3, 240, 255];
    fs::write(&path, data).unwrap();
    let first = b.json(&["tasks", "create", "build", "log delivery"]);
    let id = first["task"]["id"].as_str().unwrap();
    let text = r#"quoted "argument" + %VAR% & $HOME\路径"#;
    let ran = b.run(&[
        "tasks",
        "run",
        id,
        "--json",
        "--",
        BIN,
        "post",
        "logs",
        text,
        "--attach",
        path.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&ran.stdout).unwrap()["outcome"],
        "completed"
    );
    let posted: Value = serde_json::from_slice(&ran.stderr).unwrap();
    assert_eq!(posted["message"]["text"], text);
    let attachment = &posted["message"]["attachments"][0];
    assert_eq!(attachment["name"], "test 表格.bin");
    let target = dir.join("test 副本.bin");
    b.json(&[
        "download",
        attachment["id"].as_str().unwrap(),
        target.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&target).unwrap(), data);

    let second = b.json(&["tasks", "create", "build", "failure"]);
    let id = second["task"]["id"].as_str().unwrap();
    let failure = b.run(&["tasks", "run", id, "--json", "--", BIN, "not-a-command"]);
    assert_eq!(failure.status.code(), Some(2));
    let result: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(result["task"]["task"]["state"], "failed");
    assert_eq!(result["task"]["task"]["reason"], "exited 2");
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_signals_stop_the_child_and_release_its_claim() {
    use tokio::{io::AsyncBufReadExt, time::timeout};
    let b = Board::start();
    let limit = Duration::from_secs(20);
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let task = b.json(&["tasks", "create", "build", "interruptible"]);
        let id = task["task"]["id"].as_str().unwrap();
        // Use vb itself as a long-lived child, with a clear readiness point.
        let mut runner = tokio::process::Command::from(cli(b.home.path()))
            .env("BOARD_URL", &b.url)
            .args([
                "tasks",
                "run",
                id,
                "--",
                BIN,
                "serve",
                "--no-inspect",
                "--memory",
                "--port",
                "0",
            ])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = tokio::io::BufReader::new(runner.stdout.take().unwrap()).lines();
        let line = timeout(limit, lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(line.contains("http://"));
        let pid = runner.id().unwrap() as libc::pid_t;
        // SAFETY: The child handle is owned here and has not been reaped.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        assert_eq!(
            timeout(limit, runner.wait()).await.unwrap().unwrap().code(),
            Some(code)
        );
        // An inherited pipe stays open if the worker was left behind.
        while timeout(limit, lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .is_some()
        {}
        let current = b.json(&["read", id]);
        assert_eq!(current["message"]["task"]["state"], "ready");
        assert!(current["message"]["task"]["claim"].is_null());
    }
}

#[test]
fn read_input_reports_missing_directories_and_large_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    let big = fs::File::create(dir.path().join("big.txt")).unwrap();
    big.set_len(100 * 1024 * 1024 + 1).unwrap();
    for (args, code, reason) in [
        (
            vec!["post", "dev", "--file", "missing.txt"],
            2,
            "file_not_found",
        ),
        (vec!["post", "dev", "--file", "folder"], 2, "file_not_found"),
        (
            vec!["post", "dev", "--file", "big.txt"],
            1,
            "payload_too_large",
        ),
    ] {
        let out = cli(dir.path())
            .env("BOARD_URL", "http://127.0.0.1:1")
            .arg("--json")
            .args(&args)
            .output()
            .unwrap();
        assert!(out.stdout.is_empty());
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(doc["reason"], reason, "{doc}");
    }
}

#[test]
fn stdin_text_drops_one_trailing_newline() {
    let b = Board::start();
    let mut child = cli(b.home.path())
        .env("BOARD_URL", &b.url)
        .args(["--json", "post", "dev", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"hello from stdin\n").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["message"]["text"], "hello from stdin");
}

#[test]
fn attachments_enforce_count_and_size_limits() {
    let dir = tempfile::tempdir().unwrap();
    let big = fs::File::create(dir.path().join("big.bin")).unwrap();
    big.set_len(100 * 1024 * 1024 + 1).unwrap();
    let mut argv = vec![
        "--json".to_string(),
        "post".into(),
        "logs".into(),
        "many".into(),
    ];
    for i in 0..11 {
        argv.push("--attach".into());
        argv.push(format!("file{i}"));
    }
    let out = cli(dir.path())
        .env("BOARD_URL", "http://127.0.0.1:1")
        .args(&argv)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(doc["reason"], "too_many_attachments");
    let out = cli(dir.path())
        .env("BOARD_URL", "http://127.0.0.1:1")
        .args(["--json", "post", "logs", "big", "--attach", "big.bin"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(doc["reason"], "payload_too_large");
}

#[test]
fn concurrent_downloads_keep_the_existing_file() {
    let b = Board::start();
    let bytes: Vec<u8> = (0..=255).collect();
    fs::write(b.home.path().join("payload.bin"), &bytes).unwrap();
    let posted = b.json(&["post", "logs", "binary", "--attach", "payload.bin"]);
    let id = posted["message"]["attachments"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::remove_file(b.home.path().join("payload.bin")).unwrap();
    let spawn = || {
        cli(b.home.path())
            .env("BOARD_URL", &b.url)
            .args(["--json", "download", &id])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn().wait_with_output().unwrap();
    let second = spawn().wait_with_output().unwrap();
    let mut outcomes = vec![];
    for out in [first, second] {
        match out.status.code() {
            Some(0) => outcomes.push("downloaded"),
            Some(2) => {
                let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
                assert_eq!(doc["reason"], "file_exists");
                outcomes.push("file_exists");
            }
            other => panic!(
                "unexpected download status {other:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            ),
        }
    }
    outcomes.sort_unstable();
    assert_eq!(outcomes, vec!["downloaded", "file_exists"]);
    assert_eq!(fs::read(b.home.path().join("payload.bin")).unwrap(), bytes);
}

#[test]
fn task_claim_files_are_private_and_cleaned() {
    let b = Board::start();
    let created = b.json(&["tasks", "create", "queue", "claim file"]);
    let task = created["task"]["id"].as_str().unwrap();
    let claims = b.home.path().join("config/board/claims");
    fs::create_dir_all(&claims).unwrap();
    let old = claims.join("old.tmp");
    fs::write(&old, "partial").unwrap();
    let stale = claims.join("stale.json");
    fs::write(&stale, r#"{"until":"2000-01-01T00:00:00Z"}"#).unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86400);
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let claim = b.json(&["--as", "builder", "tasks", "claim", task]);
    assert!(claim["claim"].get("token").is_none());
    let entries: Vec<_> = fs::read_dir(&claims).unwrap().map(|e| e.unwrap()).collect();
    let names: Vec<String> = entries
        .iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with(".json"), "{names:?}");
    assert!(!old.exists());
    assert!(!stale.exists());
    let record: Value = serde_json::from_slice(&fs::read(entries[0].path()).unwrap()).unwrap();
    assert_eq!(record["board"], b.url);
    assert_eq!(record["task"], task);
    assert_eq!(record["profile"], "builder");
    assert!(record["token"].is_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(entries[0].path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    b.json(&["--as", "builder", "tasks", "complete", task, "done"]);
    assert_eq!(fs::read_dir(&claims).unwrap().count(), 0);
}

#[tokio::test]
async fn embedded_file_hooks_map_not_found_and_already_exists() {
    let b = Board::start();
    let session = b.session();
    let options = VbOptions {
        read_file: Some(Arc::new(|_| {
            Box::pin(async { Err(std::io::ErrorKind::NotFound.into()) })
        })),
        write_file: Some(Arc::new(|_, _, _| {
            Box::pin(async { Err(std::io::ErrorKind::AlreadyExists.into()) })
        })),
        ..Default::default()
    };
    let missing = session
        .vb(
            ["post", "dev", "--file", "missing.txt", "--json"],
            options.clone(),
        )
        .await;
    assert_eq!(missing.code, 2);
    let doc: Value = serde_json::from_str(&missing.stderr).unwrap();
    assert_eq!(doc["reason"], "file_not_found");
    fs::write(b.home.path().join("bin.bin"), [1, 2, 3]).unwrap();
    let posted = b.json(&["post", "logs", "binary", "--attach", "bin.bin"]);
    let id = posted["message"]["attachments"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::remove_file(b.home.path().join("bin.bin")).unwrap();
    let exists = session.vb(["download", &id, "--json"], options).await;
    assert_eq!(exists.code, 2);
    let doc: Value = serde_json::from_str(&exists.stderr).unwrap();
    assert_eq!(doc["reason"], "file_exists");
}

#[test]
fn hooks_uninstall_removes_leftovers_and_preserves_permissions_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::create_dir_all(home.join(".pi/agent/extensions")).unwrap();
    let claude = home.join(".claude/settings.json");
    fs::write(
        &claude,
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "hooks": {"Stop": [{"hooks": [
                {"command": "vb hook stop --agent claude", "timeout": 5},
                {"command": "other-hook"}
            ]}]},
            "permissions": {"allow": ["Bash(vb reply:*)", "Bash(other:*)"]}
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o640)).unwrap();
    }
    fs::write(
        home.join(".codex/hooks.json"),
        serde_json::to_vec(&json!({
            "hooks": {"Stop": [{"hooks": [{"command": "vb hook stop --agent codex"}]}]}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        home.join(".cursor/hooks.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "hooks": {"stop": [{"command": "vb hook stop --agent cursor"}]}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        home.join(".cursor/cli-config.json"),
        serde_json::to_vec(&json!({
            "permissions": {"allow": ["Shell(vb)", "Shell(other)"]}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        home.join(".pi/agent/extensions/board.ts"),
        "const COMMAND = \"vb hook stop --agent pi\"\n",
    )
    .unwrap();
    let run = || {
        cli(home)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR")
            .args(["--json", "hooks", "uninstall"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let hooks = doc["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 4, "{doc}");
    assert!(hooks.iter().all(|h| h["outcome"] == "removed"), "{doc}");
    let settings: Value = serde_json::from_slice(&fs::read(&claude).unwrap()).unwrap();
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["command"],
        "other-hook"
    );
    assert_eq!(settings["permissions"]["allow"], json!(["Bash(other:*)"]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&claude).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }
    assert!(!home.join(".codex/hooks.json").exists());
    assert!(!home.join(".cursor/hooks.json").exists());
    let cursor_config: Value =
        serde_json::from_slice(&fs::read(home.join(".cursor/cli-config.json")).unwrap()).unwrap();
    assert_eq!(
        cursor_config["permissions"]["allow"],
        json!(["Shell(other)"])
    );
    assert!(!home.join(".pi/agent/extensions/board.ts").exists());
    let leftovers: Vec<_> = fs::read_dir(home.join(".claude"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "settings.json")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let again = run();
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let doc: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert!(
        doc["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["outcome"] == "unchanged"),
        "{doc}"
    );
}

#[test]
fn serve_updates_gitignore_by_repository_root() {
    struct Kill(Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn run_serve(dir: &Path) -> Child {
        let mut child = cli(dir)
            .args(["serve", "--no-inspect", "--no-open", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stream).lines();
        let first = lines.next().unwrap().unwrap();
        assert!(first.contains("http://"), "{first}");
        let second = lines.next().unwrap().unwrap();
        assert!(second.contains("BOARD_URL=http://"), "{second}");
        child
    }
    let no_git = tempfile::tempdir().unwrap();
    let server = Kill(run_serve(no_git.path()));
    assert_eq!(
        fs::read_to_string(no_git.path().join(".gitignore")).unwrap(),
        ".board/\n"
    );
    drop(server);

    let existing = tempfile::tempdir().unwrap();
    fs::create_dir(existing.path().join(".git")).unwrap();
    fs::write(existing.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(existing.path().join(".gitignore"), "target\n.board/\n").unwrap();
    let server = Kill(run_serve(existing.path()));
    assert_eq!(
        fs::read_to_string(existing.path().join(".gitignore")).unwrap(),
        "target\n.board/\n"
    );
    drop(server);

    let linked = tempfile::tempdir().unwrap();
    fs::write(linked.path().join(".git"), "gitdir: ../elsewhere\n").unwrap();
    fs::write(linked.path().join(".gitignore"), "target").unwrap();
    let server = Kill(run_serve(linked.path()));
    assert_eq!(
        fs::read_to_string(linked.path().join(".gitignore")).unwrap(),
        "target\n.board/\n"
    );
    drop(server);
}

#[test]
fn projects_manage_reusable_resources_and_keep_unlinked_files() {
    let b = Board::start();
    let plain = |args: &[&str]| {
        let out = b.run(args);
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let project = plain(&["projects", "create", "发版", "--instructions", "核对版本"]);
    assert!(project.starts_with("proj_"));
    let p = project.as_str();
    let rule = plain(&[
        "projects",
        "add",
        p,
        "测试",
        "--rule",
        "先写用例",
        "--glob",
        "src/**",
        "--glob",
        "tests/**",
    ]);
    assert!(rule.starts_with("res_"));
    let initial = b.json(&["projects", "show", p]);
    assert_eq!(
        initial["project"]["resources"][0]["globs"],
        json!(["src/**", "tests/**"])
    );
    let version = initial["project"]["version"].to_string();
    let updated = b.json(&[
        "projects",
        "update",
        p,
        &rule,
        "复验",
        "--rule",
        "验证结果",
        "--if-version",
        &version,
    ]);
    assert_eq!(updated["project"]["resources"][0]["id"], rule);
    assert_eq!(updated["project"]["resources"][0]["globs"], json!([]));
    b.failure(
        &[
            "projects",
            "edit",
            p,
            "--name",
            "stale",
            "--if-version",
            &version,
        ],
        1,
    );
    let file = "结果.bin";
    let bytes = [0, 255, 42];
    fs::write(b.home.path().join(file), bytes).unwrap();
    let linked = b.json(&["projects", "add", p, "--attach", file]);
    let attached = &linked["project"]["resources"][1];
    let rid = attached["id"].as_str().unwrap();
    let fid = attached["value"].as_str().unwrap();
    assert_eq!(attached["kind"], "attachment");
    let output = plain(&["projects", "show", p]);
    for expected in ["核对版本", "验证结果", file, rid, fid] {
        assert!(output.contains(expected), "{output}");
    }
    b.json(&["projects", "remove", p, rid]);
    let downloaded = b.run(&["download", fid, "-"]);
    assert!(downloaded.status.success());
    assert_eq!(downloaded.stdout, bytes);
    let reattached = b.json(&["projects", "add", p, &format!("--attachment={fid}")]);
    assert_eq!(reattached["project"]["resources"][1]["value"], fid);
    b.json(&["projects", "pin", p]);
    b.json(&["projects", "archive", p]);
    assert_eq!(b.json(&["projects"])["projects"], json!([]));
    let archived = b.json(&["projects", "list", "--state", "archived", "--q", "发版"]);
    assert_eq!(archived["projects"][0]["id"], project);
    let restored = b.json(&["projects", "restore", p]);
    assert_eq!(restored["project"]["resourceCount"], 2);
    assert_eq!(restored["project"]["pinned"], true);
}

#[test]
fn projects_reject_ambiguous_writes() {
    let b = Board::start();
    for args in [
        vec!["projects", "add", "p", "name", "--rule", "a", "--note", "b"],
        vec![
            "projects",
            "add",
            "p",
            "name",
            "--link",
            "https://example.org",
            "--glob",
            "*",
        ],
        vec!["projects", "add", "p", "--note", "missing name"],
        vec!["projects", "share", "p", "alice", "remove"],
        vec!["projects", "remove", "..", "res_invalid"],
        vec!["projects", "edit", "p"],
    ] {
        assert_eq!(
            b.failure(&args, 2)["reason"],
            "invalid_arguments",
            "{args:?}"
        );
    }
}

#[test]
fn projects_move_checks_both_versions_and_preserves_the_resource() {
    let b = Board::start();
    let source = b.json(&["projects", "create", "草稿"]);
    let destination = b.json(&["projects", "create", "发布"]);
    let from = source["project"]["id"].as_str().unwrap();
    let to = destination["project"]["id"].as_str().unwrap();
    let added = b.json(&["projects", "add", from, "清单", "--note", "复查日志"]);
    let resource = added["resourceId"].as_str().unwrap();
    let source_version = added["project"]["version"].to_string();
    let destination_version = destination["project"]["version"].to_string();
    let command = |src, dst| {
        [
            "projects",
            "move",
            from,
            resource,
            to,
            "--if-version",
            src,
            "--destination-version",
            dst,
        ]
    };
    for args in [
        command("99", &destination_version),
        command(&source_version, "99"),
    ] {
        let conflict = b.failure(&args, 1);
        assert_eq!(conflict["data"]["error"]["status"], 409);
        assert_eq!(
            b.json(&["projects", "show", from])["project"],
            added["project"]
        );
        assert_eq!(
            b.json(&["projects", "show", to])["project"],
            destination["project"]
        );
    }
    let moved = b.json(&command(&source_version, &destination_version));
    assert_eq!(moved["resourceId"], resource);
    assert_eq!(moved["destination"], to);
    assert_eq!(moved["project"]["resources"], json!([]));
    assert_eq!(
        b.json(&["projects", "show", to])["project"]["resources"],
        added["project"]["resources"]
    );
}
