//! CLI reference pages rendered from the same specification as the parser.
use super::{Arg, Args, CLI, Command, default_sub, filters, usage, value};
#[cfg(test)]
use super::{TABLE, entries, name};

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
fn shown(c: &Command) -> impl Iterator<Item = &Command> {
    c.get_subcommands().filter(|s| !s.is_hide_set())
}
fn note(c: &Command) -> String {
    c.get_about().map(ToString::to_string).unwrap_or_default()
}
fn visible(c: &Command, heading: &str) -> Vec<Row> {
    c.get_arguments()
        .filter(|a| !a.is_hide_set() && a.get_help_heading() == Some(heading))
        .map(|a| {
            (
                flag(a),
                a.get_help().map(ToString::to_string).unwrap_or_default(),
            )
        })
        .collect()
}
fn flag(a: &Arg) -> String {
    let mut s = a.get_short().map(|v| format!("-{v}, ")).unwrap_or_default();
    s.push_str(&format!("--{}", a.get_long().unwrap()));
    if a.get_num_args().is_none_or(|n| n.takes_values()) {
        let v = value(a);
        s.push_str(&if a.is_require_equals_set() {
            format!(" [{v}]")
        } else {
            format!(" <{v}>")
        });
    }
    if a.is_next_line_help_set() {
        s.push_str("...");
    }
    s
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
        format!("vb {}: {}", CLI.get_version().unwrap(), note(&CLI)),
        String::new(),
        "usage: vb <command> [options]".into(),
    ];
    let mut groups: Vec<Vec<Row>> = vec![];
    let mut last = None;
    for c in shown(&CLI) {
        if embedded && c.get_next_help_heading() == Some("local") {
            continue;
        }
        if last != c.get_next_help_heading() {
            groups.push(vec![]);
            last = c.get_next_help_heading()
        }
        let group = groups.last_mut().unwrap();
        if !c.has_subcommands() || !c.is_subcommand_required_set() && default_sub(c).is_none() {
            let mut item = usage(c, None);
            if let Some(brief) = c.get_before_help() {
                item.push(' ');
                item.push_str(&brief.to_string());
            }
            group.push((item, note(c)))
        }
        for sub in shown(c) {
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
        let source = if key == "filters" {
            CLI.get_subcommands().find(|c| filters(c)).unwrap()
        } else {
            &CLI
        };
        source
            .get_arguments()
            .filter(|a| {
                a.get_help_heading() == Some(key)
                    && !a.is_hide_set()
                    && !matches!(a.get_long(), Some("help" | "version"))
            })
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
    let Some(c) = CLI.find_subcommand(&a.cmd) else {
        return root(embedded);
    };
    let sub = c.find_subcommand(&a.sub);
    let own = sub.unwrap_or(c);
    let options = visible(own, "options");
    let suffix = if options.is_empty() && !filters(own) {
        ""
    } else {
        " [options]"
    };
    let mut out = vec![
        format!("usage: vb {}{suffix}", usage(c, sub)),
        String::new(),
    ];
    out.extend(wrap(&note(own), WIDTH, " "));
    if own.get_all_aliases().next().is_some() {
        let parent = if sub.is_some() {
            format!("{} ", a.cmd)
        } else {
            String::new()
        };
        let aliases = own
            .get_all_aliases()
            .map(|v| format!("vb {parent}{v}"))
            .collect::<Vec<_>>();
        out.push(format!("\nalso: {}", aliases.join(", ")));
    }
    section(
        &mut out,
        "arguments",
        own.get_positionals()
            .filter_map(|a| Some((value(a).to_owned(), a.get_help()?.to_string())))
            .collect(),
    );
    section(
        &mut out,
        "commands",
        shown(own).map(|s| (usage(c, Some(s)), note(s))).collect(),
    );
    section(&mut out, "options", options);
    if filters(own) {
        section(&mut out, "filters", visible(own, "filters"));
        out.push(format!("  {MATCHING}"));
    }
    if let Some(examples) = own.get_after_help() {
        out.push(format!("\nexamples:\n{examples}"));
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
