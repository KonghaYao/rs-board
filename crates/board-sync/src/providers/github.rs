use super::*;
fn reaction(emoji: &str) -> Option<&str> {
    match emoji {
        "thumbs_up" | "thumbsup" | "+1" | "👍" => Some("+1"),
        "thumbs_down" | "thumbsdown" | "-1" | "👎" => Some("-1"),
        "laugh" | "laughing" | "😄" => Some("laugh"),
        "confused" | "😕" => Some("confused"),
        "tada" | "hooray" | "🎉" => Some("hooray"),
        "heart" | "❤️" | "❤" => Some("heart"),
        "rocket" | "🚀" => Some("rocket"),
        "eyes" | "👀" => Some("eyes"),
        _ => None,
    }
}
pub(super) async fn send(api: &Api<'_>, job: &Value, rendered: &str) -> Result<Value> {
    let target = required(job, "place")?;
    let location: Vec<_> = target.split(':').skip(1).collect();
    let (repo, number, review) = match location.as_slice() {
        [repo, num] | [repo, "issue", num] => (*repo, *num, None),
        [repo, num, "rc", first] => (*repo, *num, Some(*first)),
        _ => {
            return Err(err(
                "invalid_target",
                "GitHub requires an issue or pull request as a target",
            ));
        }
    };
    let root = format!("/repos/{repo}");
    let message = string(&job["copy"]["message"]);
    let path = if review.is_some() {
        format!("{root}/pulls/comments/{message}")
    } else if message.parse::<u64>().is_ok() {
        format!("{root}/issues/comments/{message}")
    } else {
        format!("{root}/issues/{number}")
    };
    let operation = required(job, "event")?;
    let body = json!({"body":rendered});
    match operation {
        "message.posted" => {
            let path = match review {
                Some(parent) => format!("{root}/pulls/{number}/comments/{parent}/replies"),
                None => format!("{root}/issues/{number}/comments"),
            };
            let sent = api.request(Method::POST, &path, &body).await?;
            let comment = id(&sent["id"]);
            if comment.is_empty() {
                return Err(err("platform_error", "GitHub didn't return a comment ID"));
            }
            return Ok(json!({"thread":target,"message":comment}));
        }
        "message.edited" if message.parse::<u64>().is_ok() => {
            api.request(Method::PATCH, &path, &body).await?;
        }
        "message.deleted" if message.parse::<u64>().is_ok() => {
            api.request(Method::DELETE, &path, &Value::Null).await?;
        }
        "reaction.added" | "reaction.removed" => {
            let Some(content) = reaction(string(&job["emoji"])) else {
                return Ok(json!({}));
            };
            let path = format!("{path}/reactions");
            let args = json!({"content":content});
            if operation == "reaction.added" {
                api.request(Method::POST, &path, &args).await?;
            } else if let Some(bot) = api.options.get("botUserId") {
                let all = api.request(Method::GET, &path, &args).await?;
                if let Some(row) = rows(&all).iter().find(|v| id(&v["user"]["id"]) == id(bot)) {
                    api.request(
                        Method::DELETE,
                        &format!("{path}/{}", id(&row["id"])),
                        &Value::Null,
                    )
                    .await?;
                }
            }
        }
        _ => {}
    }
    Ok(json!({}))
}
