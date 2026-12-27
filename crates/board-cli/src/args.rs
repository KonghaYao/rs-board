//! The command table, adapted from Board 0.86's Apache-2.0 CLI specification,
//! drives both help and option validation. Flag order is significant for grants.
use super::Fault;
#[path = "help.rs"]
mod help;
use anyhow::Result;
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
#[path = "commands.rs"]
mod commands;
#[path = "parser.rs"]
mod parser;
use clap::{Arg, Command, ValueEnum};
pub use parser::command_word;
static CLI: LazyLock<Command> = LazyLock::new(commands::tree);
fn default_sub(c: &Command) -> Option<&Command> {
    c.get_subcommands().find(|s| s.get_display_order() == 0)
}
fn filters(c: &Command) -> bool {
    c.get_arguments()
        .any(|a| a.get_help_heading() == Some("filters"))
}
fn value(a: &Arg) -> &str {
    a.get_value_names().unwrap()[0].as_str()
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
        let mut a = Self {
            io: None,
            project_upload: Default::default(),
            cmd: String::new(),
            sub: String::new(),
            pos: vec![],
            flags: vec![],
            raw: argv.into_iter().collect(),
        };
        parser::parse(&mut a)?;
        Ok(a)
    }
    pub fn completions(&self) -> Result<String> {
        let shell = clap_complete::Shell::from_str(self.arg(0).unwrap_or_default(), false)
            .map_err(|e| Fault::new("invalid_arguments", e, 2))?;
        let mut buf = Vec::new();
        clap_complete::generate(shell, &mut CLI.clone(), "vb", &mut buf);
        Ok(String::from_utf8(buf)?)
    }
    pub fn help(&self) -> String {
        help::page(self, self.io.is_some())
    }
}
fn usage(c: &Command, sub: Option<&Command>) -> String {
    let mut s = c.get_name().to_owned();
    if let Some(sc) = sub {
        for p in c
            .get_positionals()
            .filter(|a| a.get_help_heading() == Some("before-subcommand"))
        {
            s.push_str(&format!(" <{}>", value(p)));
        }
        s.push(' ');
        s.push_str(sc.get_name());
    }
    for p in sub.unwrap_or(c).get_positionals() {
        let n = value(p);
        s.push_str(&if p.is_required_set() {
            format!(" <{n}>")
        } else {
            format!(" [{n}]")
        });
        if p.get_num_args().is_some_and(|n| n.max_values() > 1) {
            s.push_str("...");
        }
    }
    if filters(sub.unwrap_or(c)) {
        s.push_str(" [filters]");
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
    fn clap_preserves_order_and_option_arity() {
        let a = parse("--json grants -pfirst create --user=ada --everyone -psecond --user bob --everyone --json").unwrap();
        assert_eq!(
            a.flags,
            [
                ("json", ""),
                ("project", "first"),
                ("user", "ada"),
                ("everyone", ""),
                ("project", "second"),
                ("user", "bob"),
                ("everyone", ""),
                ("json", "")
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
        );
        let a = parse("read -hvn10").unwrap();
        assert!(a.has("help") && a.has("version"));
        assert_eq!(a.get("limit"), Some("10"));
        for (word, expected, channel) in [
            ("dev", "me", "dev"),
            ("me dev", "me", "dev"),
            ("@ada dev", "@ada", "dev"),
            ("a@b dev", "a@b", "dev"),
        ] {
            let a = parse(&format!("read --mentions {word}")).unwrap();
            assert_eq!(a.get("mentions"), Some(expected));
            assert_eq!(a.arg(0), Some(channel));
        }
        assert_eq!(
            parse("read --mentions=ada dev").unwrap().get("mentions"),
            Some("ada")
        );
        assert!(parse("read --as").is_err());
        assert!(parse("read --json=false").is_err());
        assert!(parse("--limit 12 delete 1").is_err());
    }
    #[test]
    fn canonical_aliases_and_raw_arguments() {
        assert_eq!(parse("del 1").unwrap().cmd, "delete");
        assert_eq!(parse("inbox rm 1").unwrap().sub, "remove");
        assert_eq!(parse("download -abcde").unwrap().arg(0), Some("-abcde"));
        assert_eq!(parse("post dev -- --json").unwrap().pos, ["dev", "--json"]);
        let a = parse("tasks run 42 -- tool --json -- --mentions @ada").unwrap();
        assert_eq!(a.pos, ["42", "tool", "--json", "--", "--mentions", "@ada"]);
        assert!(!a.has("json"));
        assert!(parse("tasks run 42 cmd").is_err());
        assert!(parse("tasks run -- echo foo").is_err());
        assert!(parse("tasks run 42 43 -- echo").is_err());
    }
    #[test]
    fn only_explicit_defaults_replace_parent_commands() {
        let a = parse("typing 42 checking results --lease 20s --as ci").unwrap();
        assert_eq!(a.sub, "");
        assert_eq!(a.pos, ["42", "checking", "results"]);
        assert_eq!(parse("typing list").unwrap().sub, "list");
        assert!(parse("typing").is_err());
        assert!(parse("typing list dev extra").is_err());
        for command in ["tasks", "inbox", "schedule dev tomorrow --in 1d"] {
            assert_eq!(parse(command).unwrap().sub, "", "{command}");
        }
        for command in ["projects", "channels", "grants", "schemas"] {
            assert_eq!(parse(command).unwrap().sub, "list", "{command}");
        }
    }
    #[test]
    fn projects_default_to_filtered_list_and_validate_subcommands() {
        let a = parse("projects --state archived --q release").unwrap();
        assert_eq!(a.sub, "list");
        assert_eq!(a.get("state"), Some("archived"));
        assert_eq!(a.get("q"), Some("release"));
        assert!(parse("projects unknown").is_err());
        assert!(parse("projects move src res").is_err());
        assert!(parse("projects --glob foo show p").is_err());
        let a = parse("projects update p r --attachment=f --if-version 2 -- --label").unwrap();
        assert_eq!(a.pos, ["p", "r", "--label"]);
        assert_eq!(a.number("if-version").unwrap(), Some(2));
        assert_eq!(a.get("attachment"), Some("f"));
        assert!(
            parse("help projects move")
                .unwrap()
                .help()
                .contains("--destination-version")
        );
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
