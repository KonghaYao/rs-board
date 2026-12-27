use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use board_core::{Attachment, By};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::sync::LazyLock;

static INVALID_NAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[\p{Cf}\x{2028}\x{2029}]").unwrap());

pub fn avatar(name: &str) -> Result<Response> {
    let svg = match name {
        "claude" => include_str!("../assets/claude.svg"),
        "codex" => include_str!("../assets/codex.svg"),
        "grok" => include_str!("../assets/grok.svg"),
        "fx" => include_str!("../assets/fx.svg"),
        "pi" => include_str!("../assets/pi.svg"),
        _ => return Err(Error::new(404, "not_found", format!("no avatar: {name}"))),
    };
    Ok((
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        svg,
    )
        .into_response())
}

fn missing() -> Error {
    Error::new(404, "attachment_not_found", "attachment not found")
}
pub fn metadata<'a>(s: &'a State, r: &Request) -> Result<&'a Attachment> {
    if r.method == "POST" && r.path.starts_with("/attachments/uploads") {
        return Err(Error::new(
            501,
            "no_direct_uploads",
            "this store cannot sign upload URLs",
        ));
    }
    if r.method != "GET" {
        return Err(missing());
    }
    let id = r.path.strip_prefix("/attachments/").ok_or_else(missing)?;
    let meta = s.attachments.get(id).ok_or_else(missing)?;
    if !board_messages::attachment_readable(s, r, id) {
        return Err(missing());
    }
    Ok(meta)
}

impl Board {
    /// Store 1 byte to 4 MiB as `by` without opening a socket. Pass the
    /// original file name. Percent signs in the name are literal.
    pub async fn upload(
        &self,
        by: &By,
        name: &str,
        media_type: &str,
        data: Vec<u8>,
    ) -> Result<Attachment> {
        let r = Request {
            by: by.clone(),
            ..Request::new("POST", "/attachments")
        };
        let meta = prepare(name, media_type, data.len())?;
        write_attachment(self.clone(), r, meta, data.into()).await
    }

    /// Read bytes as `by`. Missing files and files outside the caller's
    /// grants both return `attachment_not_found`.
    pub async fn download(&self, by: &By, id: &str) -> Result<Vec<u8>> {
        let mut r = Request::new("GET", "/attachments/");
        r.by = by.clone();
        r.path.push_str(id);
        let (data, _) = read_attachment(self.clone(), r).await?;
        Ok(data)
    }
}

pub async fn upload(board: Board, r: Request, data: Bytes) -> Result<Response> {
    let name = percent_decode_str(r.headers["x-board-filename"].as_str().unwrap_or("file"))
        .decode_utf8_lossy();
    let media_type = r.headers["content-type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    let meta = prepare(&name, media_type, data.len())?;
    let attachment = write_attachment(board, r, meta, data).await?;
    Ok((StatusCode::CREATED, Json(json!({"attachment":attachment}))).into_response())
}

fn prepare(raw: &str, media_type: &str, size: usize) -> Result<Attachment> {
    if size == 0 {
        return Err(bad("the file is empty"));
    }
    if size > 4 * 1024 * 1024 {
        return Err(Error::new(413, "too_large", "attachments are at most 4 MB"));
    }
    let file = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    let name = file.trim().chars().take(255).collect::<String>();
    if name.starts_with('.') || INVALID_NAME.is_match(&name) {
        return Err(Error::new(
            400,
            "invalid_attachment",
            format!("invalid attachment name: {name}"),
        ));
    }
    let kind = media_type
        .parse::<mime::Mime>()
        .ok()
        .map(|parsed| parsed.essence_str().to_ascii_lowercase())
        .filter(|kind| !kind.is_empty())
        .unwrap_or_else(|| "application/octet-stream".into());
    let id = loop {
        let id = B64.encode(rand::random::<[u8; 16]>());
        if !id.starts_with('-') {
            break id;
        }
    };
    Ok(Attachment {
        id,
        name: if name.is_empty() { "file".into() } else { name },
        media_type: kind,
        size: size as u64,
        ..Default::default()
    })
}

async fn write_attachment(
    board: Board,
    r: Request,
    meta: Attachment,
    data: Bytes,
) -> Result<Attachment> {
    let ok = board
        .store
        .apply_commands(|s| {
            Ok(board_access::summary(s, &r)
                .as_object()
                .into_iter()
                .flatten()
                .any(|(_, v)| {
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .any(|a| a == "post" || a == "sync")
                }))
        })
        .await?;
    if !ok {
        return Err(Error::new(403, "forbidden", "cannot upload here"));
    }
    board.store.put(&meta.id, &data).await?;
    board
        .store
        .apply_commands(|s| {
            s.extra.uploaded_by[&meta.id] = json!(r.principal());
            s.attachments.insert(meta.id.clone(), meta.clone());
            Ok(meta)
        })
        .await
}

async fn read_attachment(board: Board, r: Request) -> Result<(Vec<u8>, Attachment)> {
    let meta = board.transaction(&r, |s| metadata(s, &r).cloned()).await?;
    let bytes = board.store.get(&meta.id).await?;
    Ok((bytes, meta))
}

pub async fn download(board: Board, r: Request) -> Result<Response> {
    let (data, meta) = read_attachment(board, r).await?;
    let name = utf8_percent_encode(&meta.name, NON_ALPHANUMERIC);
    Ok((
        [
            (header::CONTENT_TYPE, meta.media_type.as_str()),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename*=UTF-8''{name}"),
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_type_uses_valid_mime_essence_and_falls_back_to_octets() {
        for (raw, expected) in [
            ("TEXT/Plain; charset=utf-8", "text/plain"),
            ("application/json", "application/json"),
            ("", "application/octet-stream"),
            ("not a mime type", "application/octet-stream"),
        ] {
            let meta = prepare("data.txt", raw, 1).unwrap();
            assert_eq!(meta.media_type, expected, "raw media type: {raw:?}");
        }
    }

    #[test]
    fn prepare_rejects_hidden_and_format_control_names() {
        for name in [".hidden", "bad\u{202e}name", "bad\u{2028}name"] {
            let err = prepare(name, "text/plain", 1).unwrap_err();
            assert_eq!(err.status, 400);
            assert_eq!(err.code, "invalid_attachment");
        }
    }
}
