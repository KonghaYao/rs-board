//! The command table, adapted from Board 0.86's Apache-2.0 CLI specification,
//! drives both help and option validation. Flag order is significant for grants.
use super::Fault;
#[path = "help.rs"]
mod help;
use anyhow::{Result, ensure};
#[path = "usage.rs"]
mod usage_errors;
use serde_json::Value;
use std::sync::LazyLock;

static TABLE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("commands.json")).expect("command data"));
fn entries<'a>(item: &'a Value, key: &str) -> &'a [Value] {
    item[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn name(item: &Value) -> &str {
    item["name"].as_str().unwrap_or_default()
}
fn matches(item: &Value, word: &str) -> bool {
    name(item) == word || entries(item, "aliases").iter().any(|a| a == word)
}
fn find(list: &'static [Value], word: &str) -> Option<&'static Value> {
    list.iter().find(|c| matches(c, word))
}
fn spec(cmd: &str) -> Option<&'static Value> {
    find(entries(&TABLE, "commands"), cmd)
}
fn options(c: &Value) -> impl Iterator<Item = &Value> {
    entries(c, "options")
        .iter()
        .chain(entries(&TABLE, "globals"))
        .chain(
            entries(&TABLE, "filters")
                .iter()
                .filter(move |_| c["filters"] == true),
        )
}
fn option<'a>(word: &str, short: bool, cmd: Option<&'a Value>) -> Option<&'a Value> {
    let match_opt = |o: &&Value| {
        if short {
            o["short"] == word
        } else {
            name(o) == word
        }
    };
    if let Some(c) = cmd {
        return options(c)
            .chain(entries(c, "subcommands").iter().flat_map(options))
            .find(match_opt);
    }
    entries(&TABLE, "commands")
        .iter()
        .flat_map(|c| options(c).chain(entries(c, "subcommands").iter().flat_map(options)))
        .find(match_opt)
}
/// Resolve the canonical command before checking whether an embedded host
/// permits it, using the same option table used for ordinary commands.
pub fn command_word(argv: &[String]) -> Option<&'static str> {
    let mut it = argv.iter().peekable();
    while let Some(arg) = it.next() {
        if arg == "--" {
            return it.next().and_then(|s| spec(s)).map(name);
        }
        if let Some(token) = arg.strip_prefix("--") {
            if token.contains('=') {
                continue;
            }
            if let Some(o) = option(token, false, None)
                && o["type"] != "boolean"
                && (o["optionalValue"] != true
                    || it.peek().is_some_and(|v| *v == "me" || v.starts_with('@')))
            {
                it.next();
            }
        } else if let Some(token) = arg.strip_prefix('-') {
            let mut letters = token.chars().peekable();
            while let Some(ch) = letters.next() {
                if let Some(o) = option(&ch.to_string(), true, None)
                    && o["type"] != "boolean"
                {
                    if letters.peek().is_none() {
                        it.next();
                    }
                    break;
                }
            }
        } else {
            return spec(arg).map(name);
        }
    }
    None
}
pub struct Args {
    pub(crate) io: Option<super::embedded::Invocation>,
    // A project upload can finish even if the following resource write is canceled.
    pub(crate) project_upload: std::sync::OnceLock<String>,
    pub cmd: String,
    pub sub: String,
    pub pos: Vec<String>,
    pub flags: Vec<(String, String)>,
    pub raw: Vec<String>,
}
impl Args {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.flags
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn all(&self, key: &str) -> Vec<&str> {
        self.flags
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    pub fn arg(&self, i: usize) -> Option<&str> {
        self.pos.get(i).map(String::as_str)
    }
    pub fn number(&self, key: &str) -> Result<Option<u64>> {
        self.get(key)
            .map(|s| {
                s.parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("--{key} requires a non-negative integer"))
            })
            .transpose()
    }
    pub fn parse(argv: impl IntoIterator<Item = String>) -> Result<Self> {
        let collected = argv.into_iter().collect::<Vec<_>>();
        let mut args = Self {
            io: None,
            project_upload: Default::default(),
            raw: collected.clone(),
            cmd: String::new(),
            sub: String::new(),
            pos: vec![],
            flags: vec![],
        };
        let mut words = collected.into_iter().peekable();
        let mut raw = false;
        while let Some(arg) = words.next() {
            if !raw && arg == "--" {
                raw = true;
                continue;
            }
            let attachment = args.cmd == "download"
                && args.pos.is_empty()
                && arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.len() > 5;
            if !raw && !attachment && arg.starts_with('-') && arg != "-" {
                let long = arg.starts_with("--");
                let tail = if long { &arg[2..] } else { &arg[1..] };
                let (key, given) = if long {
                    tail.split_once('=')
                        .map(|(k, v)| (k, Some(v)))
                        .unwrap_or((tail, None))
                } else if let Some((idx, _)) = tail.char_indices().nth(1) {
                    (&tail[..idx], Some(&tail[idx..]))
                } else {
                    (tail, None)
                };
                let Some(o) = option(key, !long, spec(&args.cmd)) else {
                    return Err(usage_errors::option(&args, &arg).into());
                };
                let k = name(o);
                let value = if o["type"] == "boolean" {
                    ensure!(given.is_none(), "--{k} takes no value");
                    String::new()
                } else if let Some(v) = given {
                    v.to_owned()
                } else if o["optionalValue"] == true
                    && !words.peek().is_some_and(|s| s == "me" || s.contains('@'))
                {
                    "me".into()
                } else {
                    ensure!(
                        words
                            .peek()
                            .is_some_and(|s| !s.starts_with('-') || s == "-"),
                        "--{k} needs a value"
                    );
                    words.next().unwrap()
                };
                args.flags.push((k.to_owned(), value));
            } else if args.cmd.is_empty() {
                if arg == "tasks" && args.has("claim") {
                    return Err(
                        Fault::new("invalid_arguments", "Put --claim after tasks.", 2).into(),
                    );
                }
                if arg == "help" {
                    args.flags.push(("help".into(), String::new()));
                    continue;
                }
                let Some(c) = spec(&arg) else {
                    return Err(usage_errors::command(&args, &arg).into());
                };
                args.cmd = name(c).to_owned();
            } else {
                if args.cmd == "tasks" && args.pos.is_empty() {
                    let cmd = match arg.as_str() {
                        "comment" | "respond" => "reply",
                        other => other,
                    };
                    let given = words
                        .peek()
                        .filter(|s| !s.starts_with('-'))
                        .map(|s| s.trim_start_matches('#'));
                    if cmd == "reply"
                        || given.is_some()
                            && matches!(
                                cmd,
                                "read" | "label" | "edit" | "delete" | "react" | "typing"
                            )
                    {
                        let mut argv = vec!["vb", cmd, given.unwrap_or("<ID>")];
                        match cmd {
                            "reply" | "edit" => argv.push("<TEXT>"),
                            "label" => argv.push("<KEY=VALUE>"),
                            "react" => argv.push("<EMOJI>"),
                            _ => {}
                        }
                        return Err(Fault::new("unknown_command",format!("{arg} isn't a command for vb tasks: a task is a thread, and {cmd} works on it as on any thread."),2).next("Run it on the task's thread",&argv).next("See how to use it",&["vb",cmd,"--help"]).into());
                    }
                }
                args.pos.push(arg)
            }
        }
        if args.cmd.is_empty() {
            args.flags.push(("help".into(), String::new()));
            return Ok(args);
        }
        let c = spec(&args.cmd).unwrap();
        let subs = entries(c, "subcommands");
        let subpos = usize::from(
            c["argumentsBeforeSubcommand"] == true && !(args.has("help") && args.pos.len() == 1),
        );
        let sub = args.arg(subpos).and_then(|word| find(subs, word));
        if let Some(sc) = sub {
            args.sub = name(sc).to_owned();
            args.pos.remove(subpos);
        } else if !args.has("help") {
            let unknown = match args.cmd.as_str() {
                "inbox" | "grants" | "schemas" | "projects" => args.arg(0),
                "sources" => args.arg(1),
                "channels" | "tasks" if args.pos.len() > 1 => args.arg(0),
                "hooks" => Some(args.arg(0).unwrap_or("")),
                _ => None,
            };
            if let Some(token) = unknown {
                return Err(usage_errors::command(&args, token).into());
            }
            if let Some(d) = subs.iter().find(|s| s["default"] == true) {
                args.sub = name(d).into();
            } else if !subs.is_empty() && c["runsWithoutSubcommand"] != true {
                return Err(usage_errors::command(&args, args.arg(0).unwrap_or_default()).into());
            }
        }
        let active = sub.unwrap_or(c);
        for (k, _) in &args.flags {
            if args.cmd != "grants" && !options(active).any(|o| name(o) == k) {
                return Err(usage_errors::option(&args, &format!("--{k}")).into());
            }
        }
        if !args.has("help") && !args.has("version") {
            if args.cmd == "tasks" && args.sub == "run" {
                let n = args
                    .raw
                    .iter()
                    .position(|s| s == "--")
                    .map(|i| args.raw.len() - i - 1)
                    .unwrap_or_default();
                if n == 0 {
                    return Err(Fault::new(
                        "missing_arguments",
                        "Missing the command to run: put it after --.",
                        2,
                    )
                    .next(
                        "Run a command on a task",
                        &["vb", "tasks", "run", "<ID>", "--", "<COMMAND>"],
                    )
                    .into());
                }
                if args.pos.len() == n {
                    return Err(usage_errors::arity(&args, "tasks run", true).into());
                }
                ensure!(
                    args.pos.len() == n + 1,
                    "tasks run takes one task or channel before --."
                );
            }
            let params = entries(active, "arguments");
            let before = usize::from(c["argumentsBeforeSubcommand"] == true && sub.is_some());
            let min = params.iter().filter(|p| p["required"] == true).count() + before;
            if args.pos.len() < min {
                return Err(usage_errors::arity(&args, &usage(c, sub), true).into());
            }
            if !(args.cmd == "typing" && args.sub.is_empty())
                && !params.iter().any(|p| p["multiple"] == true)
                && args.pos.len() > params.len() + before
            {
                return Err(usage_errors::arity(&args, &usage(c, sub), false).into());
            }
        }
        Ok(args)
    }
    pub fn help(&self) -> String {
        help::page(self, self.io.is_some())
    }
}
fn flag(o: &Value) -> String {
    let mut s = o["short"]
        .as_str()
        .map(|v| format!("-{v}, "))
        .unwrap_or_default();
    s.push_str(&format!("--{}", name(o)));
    if let Some(v) = o["value"].as_str() {
        s.push_str(&if o["optionalValue"] == true {
            format!(" [{v}]")
        } else {
            format!(" <{v}>")
        })
    }
    if o["multiple"] == true {
        s.push_str("...")
    }
    s
}
fn usage(c: &Value, sub: Option<&Value>) -> String {
    let mut s = name(c).to_string();
    if let Some(sc) = sub {
        if c["argumentsBeforeSubcommand"] == true {
            s.push_str(" <key>")
        }
        s.push(' ');
        s.push_str(name(sc));
    }
    for p in entries(sub.unwrap_or(c), "arguments") {
        let n = name(p);
        s.push_str(&if p["required"] == true {
            format!(" <{n}>")
        } else {
            format!(" [{n}]")
        });
        if p["multiple"] == true {
            s.push_str("...")
        }
    }
    if sub.unwrap_or(c)["filters"] == true {
        s.push_str(" [filters]")
    }
    s
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Result<Args> {
        Args::parse(s.split_whitespace().map(String::from))
    }
    #[test]
    fn parse_command_forms() {
        let a = parse("--json read --mentions team --label a --label b -n10").unwrap();
        assert_eq!(a.get("mentions"), Some("me"));
        assert_eq!(a.arg(0), Some("team"));
        assert_eq!(a.all("label"), ["a", "b"]);
        assert_eq!(a.get("limit"), Some("10"));
        assert_eq!(
            parse("tasks run 12 -- cmd --opt").unwrap().arg(2),
            Some("--opt")
        );
        assert_eq!(parse("sources demo read abc").unwrap().pos, ["demo", "abc"]);
        assert_eq!(parse("rm 12").unwrap().cmd, "delete");
        assert_eq!(parse("inbox rm 12").unwrap().sub, "remove");
        assert!(parse("tasks create demo hi --claim").unwrap().has("claim"));
        assert!(parse("edit 12 --attach a").is_err());
        assert!(parse("tasks claim").is_err());
    }
}
