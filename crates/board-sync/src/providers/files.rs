//! Binary provider transfers run outside the board transaction. Only a file's
//! immutable metadata is committed with an imported message.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::collections::BTreeMap;

const IMPORT_BYTES_MAX: u64 = 25 * 1024 * 1024;
pub(crate) fn size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1_048_576 {
        format!("{} KB", (n + 512) / 1024)
    } else {
        format!("{:.1} MB", n as f64 / 1_048_576.)
    }
}
fn imported_name(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or_default();
    let invisible = Regex::new(r"[\p{Cf}\p{Cc}\x{2028}\x{2029}]").unwrap();
    let name = invisible.replace_all(base, "");
    let name = name
        .trim()
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    if name.is_empty() {
        "file".into()
    } else {
        name.chars().take(255).collect()
    }
}
async fn download(api: &Api<'_>, file: &Value) -> Result<Vec<u8>> {
    if file["size"].as_u64().is_some_and(|n| n > IMPORT_BYTES_MAX) {
        return Err(bad("over 25 MB"));
    }
    let request = match api.platform {
        "slack" => {
            let url = first(file, &["url_private_download", "url_private"])
                .ok_or_else(|| bad("no download URL"))?;
            let token = setting(api.options, "token").ok_or_else(|| bad("no Slack client"))?;
            api.client.get(url).bearer_auth(token)
        }
        "plain" => {
            let url = plain::file(api, file).await;
            api.client
                .get(url["url"].as_str().ok_or_else(|| bad("no download URL"))?)
        }
        _ => return Err(bad("provider has no download API")),
    };
    let mut response = request
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(network)?;
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| err("platform_error", e.to_string()))?
    {
        if data.len() as u64 + chunk.len() as u64 > IMPORT_BYTES_MAX {
            return Err(bad("over 25 MB"));
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() {
        return Err(bad("empty file"));
    }
    Ok(data)
}
pub(crate) struct PreparedFiles {
    pub attachments: Vec<Attachment>,
    pub writes: Vec<(String, Vec<u8>)>,
}
pub(crate) async fn prepare_files(
    platform: &str,
    options: &Value,
    event: &mut Value,
) -> Result<PreparedFiles> {
    let mut prepared = PreparedFiles {
        attachments: Vec::new(),
        writes: Vec::new(),
    };
    if event["kind"] != "message" || rows(&event["files"]).is_empty() {
        return Ok(prepared);
    }
    let api = Api::new(platform, options)?;
    let mut notes = Vec::new();
    for file in rows(&event["files"]) {
        let name = imported_name(first(file, &["name", "fileName", "title"]).unwrap_or("file"));
        let meta = first(file, &["mimetype", "mimeType", "fileMimeType"])
            .unwrap_or("application/octet-stream");
        let got = if prepared.attachments.len() >= 10 {
            Err(bad("at most 10 files"))
        } else {
            download(&api, file).await
        };
        match got {
            Ok(data) => {
                let id = loop {
                    let id = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
                    if !id.starts_with('-') {
                        break id;
                    }
                };
                prepared.writes.push((id.clone(), data));
                prepared.attachments.push(Attachment {
                    id,
                    media_type: meta.to_owned(),
                    name,
                    size: prepared.writes.last().map_or(0, |(_, d)| d.len() as u64),
                    ..Default::default()
                })
            }
            Err(error) => {
                let n = file["size"]
                    .as_u64()
                    .map(|n| format!(" ({})", size(n)))
                    .unwrap_or_default();
                notes.push(format!("📎 {name}{n} didn't come over: {}", error.message));
            }
        }
    }
    if !notes.is_empty() {
        let text = string(&event["text"]);
        event["text"] = json!(if text.is_empty() {
            notes.join("\n")
        } else {
            format!("{text}\n\n{}", notes.join("\n"))
        });
    }
    if !prepared.attachments.is_empty() {
        event["attachments"] =
            Value::Array(prepared.attachments.iter().map(|f| json!(f.id)).collect())
    }
    Ok(prepared)
}
fn slack_filename(file: &Value) -> String {
    let name = string(&file["name"]);
    let media = string(&file["type"]);
    let text = media.starts_with("text/")
        || matches!(
            media,
            "application/json"
                | "application/x-ndjson"
                | "application/xml"
                | "application/yaml"
                | "application/x-yaml"
                | "application/javascript"
                | "application/x-sh"
        );
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default();
    if text
        && !matches!(
            extension.as_str(),
            "txt"
                | "md"
                | "markdown"
                | "csv"
                | "json"
                | "yaml"
                | "yml"
                | "xml"
                | "html"
                | "css"
                | "js"
                | "ts"
                | "py"
                | "rb"
                | "go"
                | "rs"
                | "java"
                | "c"
                | "h"
                | "cpp"
                | "sh"
                | "bash"
                | "sql"
                | "diff"
                | "patch"
        )
    {
        format!("{name}.txt")
    } else {
        name.into()
    }
}
pub(crate) async fn upload(job: &Value, files: &BTreeMap<String, Vec<u8>>) -> Result<Value> {
    let api = Api::new(required(job, "platform")?, &job["options"])?;
    let mut location = required(job, "place")?.split(':').skip(1);
    let channel = location.next().ok_or_else(|| bad("missing channel"))?;
    let ts = location.next().ok_or_else(|| bad("missing thread"))?;
    let mut uploaded = Vec::new();
    let mut ids = Vec::new();
    for file in rows(&job["message"]["attachments"]) {
        let name = slack_filename(file);
        let file_id = required(file, "id")?;
        let data = files
            .get(file_id)
            .ok_or_else(|| bad(format!("missing attachment {file_id}")))?;
        let target = api
            .request(
                Method::GET,
                "/files.getUploadURLExternal",
                &json!({"filename":name,"length":data.len()}),
            )
            .await?;
        let url = required(&target, "upload_url")?;
        let id = required(&target, "file_id")?;
        let response = api
            .client
            .post(url)
            .header("content-type", "application/octet-stream")
            .body(data.clone())
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        let retry_after = retry_after_ms(&response);
        if status.as_u16() == 429 {
            return Err(with_retry_after(
                err("ratelimited", "rate limited"),
                retry_after,
            ));
        }
        response.error_for_status().map_err(network)?;
        uploaded.push(json!({"id":id,"title":file["name"]}));
        ids.push(id.to_owned());
    }
    api.request(
        Method::POST,
        "/files.completeUploadExternal",
        &json!({"files":uploaded,"channel_id":channel,"thread_ts":ts}),
    )
    .await?;
    Ok(json!(ids))
}
