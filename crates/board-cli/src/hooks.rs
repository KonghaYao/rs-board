//! Detect and remove the entries left by earlier releases only.
use super::*;
use std::{env, path::Path};
async fn save(file: &Path, value: &Value) -> Result<()> {
    let temp = file.with_extension(format!("board-{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temp, format!("{value:#}\n")).await?;
    let permissions = tokio::fs::metadata(file).await?.permissions();
    tokio::fs::set_permissions(&temp, permissions).await?;
    tokio::fs::rename(temp, file).await?;
    Ok(())
}
async fn remove(agent: &str, path: &Path) -> Result<bool> {
    let input = match tokio::fs::read_to_string(path).await {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let marker = regex::Regex::new(r" hook stop --agent (?:claude|codex|cursor|pi)(?:\s|$)")?;
    if agent == "pi" {
        let matched = input
            .lines()
            .filter_map(|line| line.strip_prefix("const COMMAND = "))
            .filter_map(|s| serde_json::from_str::<String>(s).ok())
            .any(|s| marker.is_match(&s));
        if matched {
            tokio::fs::remove_file(path).await?
        }
        return Ok(matched);
    }
    let mut settings: Value = serde_json::from_str(&input)?;
    let key = if agent == "cursor" { "stop" } else { "Stop" };
    let mut ours = vec![];
    let mut keep = |entry: &Value| {
        let cmd = str_at(entry, "command");
        if let Some(m) = marker.find(cmd) {
            ours.push(cmd[..m.start()].to_owned());
            false
        } else {
            true
        }
    };
    let Some(hooks) = settings["hooks"][key].as_array_mut() else {
        return Ok(false);
    };
    if agent == "cursor" {
        hooks.retain(&mut keep)
    } else {
        hooks.retain_mut(|group| {
            if let Some(list) = group["hooks"].as_array_mut() {
                list.retain(&mut keep);
                !list.is_empty()
            } else {
                true
            }
        });
    }
    if ours.is_empty() {
        return Ok(false);
    }
    if hooks.is_empty() {
        settings["hooks"].as_object_mut().unwrap().remove(key);
    }
    if agent == "claude" {
        if let Some(allowed) = settings
            .get_mut("permissions")
            .and_then(|v| v.get_mut("allow"))
            .and_then(Value::as_array_mut)
        {
            allowed.retain(|v| {
                !ours.iter().any(|s| {
                    ["reply", "post", "read", "channels", "update"]
                        .iter()
                        .any(|k| v == &format!("Bash({s} {k}:*)"))
                })
            })
        }
    } else if agent == "cursor" && ours.iter().any(|s| s == "vb") {
        let file = path.with_file_name("cli-config.json");
        let exists = tokio::fs::metadata(&file).await.is_ok_and(|m| m.is_file());
        if exists {
            let mut config: Value = serde_json::from_slice(&tokio::fs::read(&file).await?)?;
            if let Some(allowed) = config["permissions"]["allow"].as_array_mut() {
                allowed.retain(|v| v != "Shell(vb)");
                save(&file, &config).await?;
            }
        }
    }
    if settings["hooks"] == json!({})
        && settings
            .as_object()
            .is_some_and(|m| m.keys().all(|k| k == "version" || k == "hooks"))
    {
        tokio::fs::remove_file(path).await?
    } else {
        save(path, &settings).await?
    }
    Ok(true)
}
pub async fn uninstall(a: &Args) -> Result<()> {
    let home = env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(env::home_dir)
        .context("Cannot find your home directory")?;
    let at = |var: &str, d: &str| {
        env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(d))
    };
    let all = [
        (
            "claude",
            "Claude Code",
            at("CLAUDE_CONFIG_DIR", ".claude").join("settings.json"),
        ),
        (
            "codex",
            "Codex",
            at("CODEX_HOME", ".codex").join("hooks.json"),
        ),
        ("cursor", "Cursor", home.join(".cursor/hooks.json")),
        (
            "pi",
            "Pi",
            at("PI_CODING_AGENT_DIR", ".pi/agent").join("extensions/board.ts"),
        ),
    ];
    for s in &a.pos {
        ensure!(
            all.iter().any(|v| v.0 == s),
            "Unknown agent {s}. The agents are claude, codex, cursor, pi."
        )
    }
    let mut rows = vec![];
    let mut hooks = vec![];
    for (agent, title, path) in all {
        if !a.pos.is_empty() && !a.pos.iter().any(|s| s == agent) {
            continue;
        }
        let removed = remove(agent, &path).await?;
        hooks.push(json!({"agent":agent,"outcome":if removed{"removed"}else{"unchanged"},"file":removed.then_some(&path)}));
        let short = path
            .strip_prefix(&home)
            .map(|p| PathBuf::from("~").join(p))
            .unwrap_or(path);
        rows.push(vec![
            title.into(),
            if removed {
                "removed".into()
            } else {
                "not installed".into()
            },
            if removed {
                short.display().to_string()
            } else {
                String::new()
            },
        ])
    }
    a.output(json!({"hooks":hooks}), render::table(rows));
    Ok(())
}
