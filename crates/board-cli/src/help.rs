//! CLI reference pages rendered from the same specification as the parser.
use super::{Args, TABLE, Value, entries, find, flag, name, spec, usage};

type Row = (String, String);
const WIDTH: usize = 80;
const MATCHING: &str =
    "Labels match a message or its thread's root. Repeated flags must all match.";
fn wrap(text: &str, width: usize, gap: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(gap) {
        if !line.is_empty() {
            if line.chars().count() + gap.len() + word.chars().count() > width {
                lines.push(std::mem::take(&mut line))
            } else {
                line.push_str(gap)
            }
        }
        line.push_str(word)
    }
    if !line.is_empty() {
        lines.push(line)
    }
    lines
}
fn label(out: &mut Vec<String>, label: &str, text: &str, separator: &str) {
    for (i, line) in wrap(text, WIDTH - 10, separator).iter().enumerate() {
        out.push(format!("{:10}{line}", if i == 0 { label } else { "" }))
    }
}
fn shown<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    entries(v, k).iter().filter(|item| item["hidden"] != true)
}
fn note(e: &Value) -> String {
    e["description"].as_str().unwrap_or_default().to_owned()
}
fn width(rows: &[Row]) -> usize {
    rows.iter()
        .map(|(title, _)| title.chars().count())
        .max()
        .unwrap_or_default()
        .min(34)
}
fn rows(out: &mut Vec<String>, items: &[Row], pad: usize) {
    let indent = " ".repeat(pad + 4);
    for (subject, text) in items {
        let mut first = format!("  {subject:pad$}  ");
        if subject.chars().count() > pad {
            out.push(format!("  {subject}"));
            first = indent.clone()
        }
        let mut lines = wrap(text, WIDTH - indent.len(), " ").into_iter();
        first.push_str(&lines.next().unwrap_or_default());
        out.push(first.trim_end().to_owned());
        out.extend(lines.map(|s| format!("{indent}{s}")))
    }
}
fn section(out: &mut Vec<String>, title: &str, items: Vec<Row>) {
    if !items.is_empty() {
        out.push(format!("\n{title}:"));
        rows(out, &items, width(&items))
    }
}
fn root(embedded: bool) -> String {
    let mut out = vec![
        format!(
            "vb {}: a standalone message board for people and agents",
            env!("CARGO_PKG_VERSION")
        ),
        String::new(),
        "usage: vb <command> [options]".into(),
    ];
    let mut groups: Vec<Vec<Row>> = vec![];
    let mut last = None;
    for c in shown(&TABLE, "commands") {
        if embedded && c["group"] == "local" {
            continue;
        }
        if last != Some(&c["group"]) {
            groups.push(vec![]);
            last = Some(&c["group"])
        }
        let group = groups.last_mut().unwrap();
        let subs = entries(c, "subcommands");
        if subs.is_empty()
            || c["runsWithoutSubcommand"] == true && !subs.iter().any(|s| s["default"] == true)
        {
            let mut item = usage(c, None);
            if let Some(brief) = c["brief"].as_str() {
                item.push(' ');
                item.push_str(brief)
            }
            group.push((item, note(c)))
        }
        for sub in shown(c, "subcommands") {
            group.push((usage(c, Some(sub)), note(sub)))
        }
    }
    let pad = groups.iter().map(|g| width(g)).max().unwrap_or_default();
    for entries in groups {
        out.push(String::new());
        rows(&mut out, &entries, pad)
    }
    out.push(String::new());
    let flags = |key| {
        shown(&TABLE, key)
            .filter(|item| !matches!(name(item), "help" | "version"))
            .map(flag)
            .collect::<Vec<_>>()
            .join("  ")
    };
    label(&mut out, "filters:", &flags("filters"), "  ");
    label(&mut out, "", MATCHING, " ");
    label(&mut out, "global:", &flags("globals"), "  ");
    label(
        &mut out,
        "json:",
        "one object with { threads, cursor } for read <channel> or { message, replies, cursor } for read <id> (message is the thread root)",
        " ",
    );
    label(
        &mut out,
        "text:",
        "Pass - to read from stdin. You may omit the text with --attach.",
        " ",
    );
    label(
        &mut out,
        "env:",
        "BOARD_URL  BOARD_TOKEN  BOARD_PROFILE  BOARD_AVATAR",
        "  ",
    );
    out.push("\na command's own help: vb <command> --help".into());
    out.join("\n")
}
pub fn page(a: &Args, embedded: bool) -> String {
    let Some(c) = spec(&a.cmd) else {
        return root(embedded);
    };
    let sub = find(entries(c, "subcommands"), &a.sub);
    let own = sub.unwrap_or(c);
    let options = shown(own, "options")
        .map(|v| (flag(v), note(v)))
        .collect::<Vec<_>>();
    let suffix = if options.is_empty() && own["filters"] != true {
        ""
    } else {
        " [options]"
    };
    let mut out = vec![
        format!("usage: vb {}{suffix}", usage(c, sub)),
        String::new(),
    ];
    out.extend(wrap(&note(own), WIDTH, " "));
    if !entries(own, "aliases").is_empty() {
        let parent = if sub.is_some() {
            format!("{} ", a.cmd)
        } else {
            String::new()
        };
        let aliases = entries(own, "aliases")
            .iter()
            .filter_map(Value::as_str)
            .map(|v| format!("vb {parent}{v}"))
            .collect::<Vec<_>>();
        out.push(format!("\nalso: {}", aliases.join(", ")));
    }
    section(
        &mut out,
        "arguments",
        shown(own, "arguments")
            .filter(|v| v["description"].is_string())
            .map(|v| (name(v).into(), note(v)))
            .collect(),
    );
    section(
        &mut out,
        "commands",
        shown(own, "subcommands")
            .map(|s| (usage(c, Some(s)), note(s)))
            .collect(),
    );
    section(&mut out, "options", options);
    if own["filters"] == true {
        section(
            &mut out,
            "filters",
            shown(&TABLE, "filters")
                .map(|v| (flag(v), note(v)))
                .collect(),
        );
        out.push(format!("  {MATCHING}"));
    }
    if !entries(own, "examples").is_empty() {
        out.push("\nexamples:".into());
        for (i, e) in entries(own, "examples").iter().enumerate() {
            if i > 0 {
                out.push(String::new())
            }
            out.push(format!(
                "  {}\n    vb {}",
                name(e),
                e["value"].as_str().unwrap_or_default()
            ))
        }
    }
    out.push(String::new());
    label(
        &mut out,
        "global:",
        "--json  --as <profile>  --url <url>",
        "  ",
    );
    label(
        &mut out,
        "",
        "and the rest every command takes: vb help",
        " ",
    );
    out.join("\n")
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(line: &str) -> Args {
        Args::parse(line.split_whitespace().map(String::from)).unwrap()
    }
    #[test]
    fn overview_fits_and_help_aliases_agree() {
        let all = root(false);
        for line in all.lines() {
            assert!(line.chars().count() <= WIDTH, "{line}")
        }
        assert!(all.contains("wait [channel|id] [filters] [--after id] [--timeout 10m]"));
        assert!(all.contains("post <channel|id> [text] [--label k=v]... [--attach file]..."));
        assert_eq!(
            page(&parse("help rm"), false),
            page(&parse("delete --help"), false)
        );
        assert_eq!(
            page(&parse("inbox rm --help"), false),
            page(&parse("help inbox remove"), false)
        );
        assert!(
            page(&parse("sources slack read --help"), false)
                .starts_with("usage: vb sources <key> read <target> [options]")
        );
        assert!(
            page(&parse("read --help"), false)
                .starts_with("usage: vb read [channel|id|link] [filters] [options]")
        );
    }
    #[test]
    fn every_example_reaches_the_expected_command() {
        let words = regex::Regex::new(r#"'([^']*)'|"([^"]*)"|(\S+)"#).unwrap();
        for cmd in entries(&TABLE, "commands") {
            for spec in std::iter::once(cmd).chain(entries(cmd, "subcommands")) {
                for example in entries(spec, "examples") {
                    let line = example["value"].as_str().unwrap();
                    let mut args = words
                        .captures_iter(line)
                        .map(|c| {
                            c.iter()
                                .skip(1)
                                .flatten()
                                .next()
                                .unwrap()
                                .as_str()
                                .to_owned()
                        })
                        .collect::<Vec<_>>();
                    let pos = args.iter().position(|s| s == "--").unwrap_or(args.len());
                    args.insert(pos, "--help".into());
                    let args = Args::parse(args).unwrap_or_else(|e| panic!("{line}: {e}"));
                    assert_eq!(args.cmd, name(cmd), "{line}");
                    assert_eq!(
                        args.sub,
                        if name(cmd) == name(spec) {
                            ""
                        } else {
                            name(spec)
                        },
                        "{line}"
                    )
                }
            }
        }
    }
}
