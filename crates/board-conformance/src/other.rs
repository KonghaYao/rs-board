//! Ephemeral typing leases and file transfer checks.
use super::*;
use tokio::time::Instant;

async fn typing(c: &Ctx, id: &str, lease: u32, status: Option<&str>) -> Result<Value> {
    let mut body = json!({"lease":lease});
    if let Some(status) = status {
        body["status"] = json!(status);
    }
    c.post(&format!("/messages/{}/typing", enc(id)), body).await
}
async fn page(c: &Ctx, thread: &str, after: Option<&str>) -> Result<(String, Vec<Value>)> {
    let mut path = format!("/typing?channel={}", enc(&c.channel));
    if let Some(cursor) = after {
        path.push_str(&format!("&after={}&wait=3", enc(cursor)));
    }
    let page = c.get(&path).await?;
    let cursor = page["cursor"].as_str().context("typing cursor missing")?;
    let active = page["typing"]
        .as_array()
        .context("typing list missing")?
        .iter()
        .filter(|v| v["thread"] == thread)
        .cloned()
        .collect();
    Ok((cursor.to_owned(), active))
}
async fn active(c: &Ctx, thread: &str) -> Result<Vec<Value>> {
    Ok(page(c, thread, None).await?.1)
}
async fn wait_for(c: &Ctx, thread: &str, mut cursor: String, expected: bool) -> Result<String> {
    let start = Instant::now();
    loop {
        let (next, entries) = page(c, thread, Some(&cursor)).await?;
        if entries
            .iter()
            .any(|entry| entry["actor"]["id"] == c.me["actor"])
            == expected
        {
            return Ok(next);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "typing did not change within ten seconds"
        );
        cursor = next;
    }
}

async fn leases(c: &Ctx, i: usize) -> Result<()> {
    let thread = &c.root("conformance: a thread to type in").await?;
    match i {
        97 => {
            let reply = c.reply(thread, "conformance: a reply in it").await?;
            ensure!(active(c, thread).await?.is_empty());
            let status = "conformance: typing";
            ensure!(typing(c, &reply, 5, Some(status)).await?["targets"].is_array());
            let entries = active(c, thread).await?;
            let [one] = entries.as_slice() else {
                bail!("expected one typing entry")
            };
            ensure!(
                one["actor"]["id"] == c.me["actor"]
                    && one["channel"] == c.channel
                    && one["status"] == status
            );
        }
        98 => {
            typing(c, thread, 5, Some("conformance: first")).await?;
            typing(c, thread, 5, None).await?;
            let entries = active(c, thread).await?;
            ensure!(
                entries.len() == 1 && entries[0].get("status").is_none(),
                "typing status did not clear"
            );
        }
        99 => {
            let other = c.profile("conformance");
            let who = other.get("/me").await?;
            if who["actor"] == c.me["actor"] {
                bail!("skip: this credential writes as one actor only")
            }
            typing(c, thread, 5, None).await?;
            typing(&other, thread, 5, Some("conformance: second")).await?;
            typing(c, thread, 5, None).await?;
            let actors = active(&other, thread)
                .await?
                .into_iter()
                .map(|v| v["actor"]["id"].clone())
                .collect::<Vec<_>>();
            ensure!(
                actors == [c.me["actor"].clone(), who["actor"].clone()],
                "typing order changed"
            );
        }
        100 => {
            let (cursor, entries) = page(c, thread, None).await?;
            ensure!(!entries.iter().any(|v| v["actor"]["id"] == c.me["actor"]));
            let begin = async {
                sleep(Duration::from_millis(200)).await;
                typing(c, thread, 1, None).await
            };
            let (next, _) = tokio::try_join!(wait_for(c, thread, cursor, true), begin)?;
            wait_for(c, thread, next, false).await?;
        }
        101 => {
            typing(c, thread, 30, None).await?;
            ensure!(active(c, thread).await?.len() == 1);
            c.reply(thread, "conformance: what it was typing").await?;
            let start = Instant::now();
            while !active(c, thread).await?.is_empty() {
                ensure!(
                    start.elapsed() < Duration::from_secs(10),
                    "post did not stop typing"
                );
                sleep(Duration::from_millis(100)).await;
            }
        }
        102 => {
            let reader = c.can(&format!("{}=read", c.channel));
            reader
                .expect(
                    &format!("/messages/{}/typing", enc(thread)),
                    json!({"lease":1}),
                    403,
                    "",
                )
                .await?;
            ensure!(active(c, thread).await?.is_empty());
            typing(c, thread, 5, None).await?;
            ensure!(active(&reader, thread).await?.len() == 1);
            let elsewhere = c.can(&format!("{}/elsewhere=read", c.channel));
            let list = elsewhere.get("/typing").await?;
            ensure!(
                !list["typing"]
                    .as_array()
                    .context("typing list missing")?
                    .iter()
                    .any(|v| v["thread"] == *thread)
            );
        }
        _ => bail!("unknown typing check {i}"),
    }
    Ok(())
}

async fn attachments(c: &Ctx, i: usize) -> Result<()> {
    let name = match i {
        123 => "conformance.txt",
        124 => ".conformance",
        125 => {
            c.get(&format!("/tasks?channel={}&limit=1", enc(&c.channel)))
                .await?;
            "conformance-task.txt"
        }
        _ => bail!("unknown file check {i}"),
    };
    let bytes = format!(
        "conformance {}{}\n",
        c.label,
        if i == 125 { ": a task's file" } else { "" }
    )
    .into_bytes();
    let response = c
        .request("POST", "/attachments")
        .header("content-type", "text/plain")
        .header("x-board-filename", name)
        .body(bytes.clone())
        .send()
        .await?;
    let status = response.status().as_u16();
    let file = response.json::<Value>().await?;
    if status == 501 {
        bail!(
            "HTTP 501 {} on /attachments: {}",
            text(&file["error"]["code"]),
            text(&file["error"]["message"])
        )
    }
    if i == 124 {
        ensure!(
            status == 400 && file["error"]["code"] == "invalid_attachment",
            "expected 400 invalid_attachment, got {status}"
        );
        return Ok(());
    }
    ensure!((200..300).contains(&status), "upload failed with {status}");
    let id = file["attachment"]["id"]
        .as_str()
        .context("attachment id missing")?;
    let carries = |m: &Value| rows(&m["attachments"]).iter().any(|a| a["id"] == id);
    let body = json!({"channel":c.channel,"labels":c.labels,"text":"conformance: a file","attachments":[id],"noSync":true});
    if i == 125 {
        let response = c.post("/tasks", body).await?;
        let root = &response["task"];
        ensure!(carries(root) && root["task"]["state"] == "ready");
        ensure!(carries(&c.read(text(&root["id"])).await?));
    } else {
        let response = c.post("/messages", body).await?;
        ensure!(
            carries(&response["message"]),
            "attachment missing from post"
        );
        let got = c
            .request("GET", &format!("/attachments/{}", enc(id)))
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        ensure!(
            got.as_ref() == bytes.as_slice(),
            "downloaded file differs from upload"
        );
    }
    Ok(())
}
pub(super) async fn check(c: &Ctx, i: usize) -> Result<()> {
    if i <= 102 {
        leases(c, i).await
    } else {
        attachments(c, i).await
    }
}
