//! Platform locations are stored under a sync key. Resolving a link never needs a network request.
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub struct Location {
    pub platform: &'static str,
    pub thread: String,
    pub message: Option<String>,
}

fn digits(input: &str) -> bool {
    !input.is_empty() && input.bytes().all(|c| c.is_ascii_digit())
}

/// Return the platform IDs independent of a particular installation's key.
pub fn locate(url: &str) -> Option<Location> {
    let raw = url.trim().strip_prefix("https://")?;
    let (host, path) = raw.split_once('/')?;
    let segments: Vec<_> = path.split(['?', '#']).next()?.split('/').collect();
    if host == "github.com" {
        let [owner, repo, kind, number, ..] = segments[..] else {
            return None;
        };
        if !digits(number) || owner.is_empty() || repo.is_empty() {
            return None;
        }
        let prefix = match kind {
            "pull" => "",
            "issues" => "issue:",
            _ => return None,
        };
        let message = match path.split_once('#') {
            Some((_, anchor)) => {
                let id = anchor.strip_prefix("issuecomment-").or_else(|| {
                    (kind == "pull")
                        .then(|| anchor.strip_prefix("discussion_r"))
                        .flatten()
                })?;
                if !digits(id) {
                    return None;
                }
                Some(id.into())
            }
            None => None,
        };
        return Some(Location {
            platform: "github",
            thread: format!("{owner}/{repo}:{prefix}{number}"),
            message,
        });
    }
    if host == "app.plain.com" {
        let ["workspace", workspace, "thread", thread, ..] = segments[..] else {
            return None;
        };
        if workspace.starts_with("w_") && thread.starts_with("th_") {
            return Some(Location {
                platform: "plain",
                thread: format!("{workspace}:{thread}"),
                message: None,
            });
        }
    }
    if host.ends_with(".slack.com") {
        let ["archives", channel, stamp, ..] = segments[..] else {
            return None;
        };
        let raw = stamp.strip_prefix('p')?;
        if !digits(raw) || raw.len() <= 6 {
            return None;
        }
        let (seconds, micros) = raw.split_at(raw.len() - 6);
        let ts = format!("{seconds}.{micros}");
        let thread = path
            .split_once('?')
            .and_then(|(_, options)| {
                options
                    .split('&')
                    .find_map(|arg| arg.strip_prefix("thread_ts="))
            })
            .unwrap_or(&ts);
        return Some(Location {
            platform: "slack",
            thread: format!("{channel}:{thread}"),
            message: Some(ts),
        });
    }
    None
}

/// GitHub gives comments stable links. Other providers may require a live permalink lookup.
pub fn url(platform: &str, copy: &Value) -> Option<String> {
    let (_, source) = copy["thread"].as_str()?.split_once(':')?;
    let message = copy["message"].as_str()?;
    match platform {
        "github" => {
            let mut segments = source.split(':');
            let repo = segments.next()?;
            let first = segments.next()?;
            let (kind, number) = if first == "issue" {
                ("issues", segments.next()?)
            } else {
                ("pull", first)
            };
            if !digits(number) || !repo.contains('/') {
                return None;
            }
            let mut url = format!("https://github.com/{repo}/{kind}/{number}");
            if digits(message) {
                url.push_str(if segments.next() == Some("rc") {
                    "#discussion_r"
                } else {
                    "#issuecomment-"
                });
                url.push_str(message);
            }
            Some(url)
        }
        "plain" => {
            let (workspace, thread) = source.split_once(':')?;
            Some(format!(
                "https://app.plain.com/workspace/{workspace}/thread/{thread}"
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_links_name_the_pr_and_slack_replies_keep_their_thread() {
        let copy = serde_json::json!({"thread":"work:a/repo:12:rc:3","message":"13"});
        let href = url("github", &copy).unwrap();
        assert_eq!(href, "https://github.com/a/repo/pull/12#discussion_r13");
        assert_eq!(
            locate(&href).unwrap(),
            Location {
                platform: "github",
                thread: "a/repo:12".into(),
                message: Some("13".into())
            }
        );
        assert_eq!(locate("https://team.slack.com/archives/C42/p1727000001123456?thread_ts=1727000000.123456&cid=C42").unwrap(),
            Location{platform:"slack",thread:"C42:1727000000.123456".into(),message:Some("1727000001.123456".into())});
        assert!(locate("https://github.com/x/y/issues/12#discussion_r13").is_none());
    }
}
