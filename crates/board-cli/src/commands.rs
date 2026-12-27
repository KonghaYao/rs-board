//! Build the clap tree once. JSON is only the input format; consumers inspect clap.
use super::*;
use clap::{ArgAction, builder::PossibleValuesParser};
use clap_complete::Shell;

fn base(id: &str) -> Command {
    Command::new(id.to_owned())
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .disable_version_flag(true)
}

fn option(o: &Value, heading: &'static str) -> Arg {
    let id = name(o);
    // Append, including for switches, preserves every occurrence and its index.
    let mut a = Arg::new(id.to_owned())
        .long(id.to_owned())
        .action(ArgAction::Append)
        .help_heading(heading)
        .hide(o["hidden"] == true);
    if let Some(short) = o["short"].as_str() {
        a = a.short(short.chars().next().unwrap());
    }
    if let Some(help) = o["description"].as_str() {
        a = a.help(help.to_owned());
    }
    if o["type"] == "boolean" {
        return a.num_args(0).default_missing_value("");
    }
    a = a.value_name(o["value"].as_str().unwrap_or(id).to_owned());
    if o["optionalValue"] == true {
        a = a
            .num_args(0..=1)
            .require_equals(true)
            .default_missing_value("me");
    }
    if o["multiple"] == true {
        a = a.next_line_help(true);
    }
    a
}

fn build(data: &Value, s: &Value) -> Command {
    let mut cmd = base(name(s))
        .hide(s["hidden"] == true)
        .visible_aliases(
            entries(s, "aliases")
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        )
        // default_sub reserves order 0 for an explicit default. Otherwise
        // clap assigns it to the first child, e.g. "typing list".
        .next_display_order(1)
        .subcommands(entries(s, "subcommands").iter().map(|sub| build(data, sub)))
        .subcommand_required(
            !entries(s, "subcommands").is_empty() && s["runsWithoutSubcommand"] != true,
        )
        .subcommand_negates_reqs(true);
    if s["default"] == true {
        cmd = cmd.display_order(0);
    }
    if let Some(desc) = s["description"].as_str() {
        cmd = cmd.about(desc.to_owned());
    }
    if let Some(brief) = s["brief"].as_str() {
        cmd = cmd.before_help(brief.to_owned());
    }
    let examples = entries(s, "examples")
        .iter()
        .map(|e| {
            format!(
                "  {}\n    vb {}",
                name(e),
                e["value"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    if !examples.is_empty() {
        cmd = cmd.after_help(examples.join("\n\n"));
    }
    for p in entries(s, "arguments") {
        let mut a = Arg::new(format!("pos:{}", name(p)))
            .value_name(name(p).to_owned())
            .required(p["required"] == true);
        if s["argumentsBeforeSubcommand"] == true {
            a = a.help_heading("before-subcommand");
        }
        if let Some(help) = p["description"].as_str() {
            a = a.help(help.to_owned());
        }
        if p["multiple"] == true {
            a = a.num_args(1..);
        }
        if name(s) == "typing" && name(p) == "status" {
            a = a.num_args(1..);
        }
        if name(s) == "run" && name(p) == "cmd" {
            a = a.last(true);
        }
        if name(s) == "completions" {
            a = a.value_parser(PossibleValuesParser::new(
                Shell::value_variants()
                    .iter()
                    .filter_map(ValueEnum::to_possible_value),
            ));
        }
        cmd = cmd.arg(a);
    }
    for key in ["options", "globals", "filters"] {
        if key == "filters" && s["filters"] != true {
            continue;
        }
        let list = if key == "options" { s } else { data };
        cmd = cmd.args(entries(list, key).iter().map(|o| option(o, key)));
    }
    cmd
}

pub(super) fn tree() -> Command {
    let mut cmd = base("vb")
        .no_binary_name(true)
        .version(env!("CARGO_PKG_VERSION"))
        .about("a standalone message board for people and agents");
    for (i, c) in entries(&TABLE, "commands").iter().enumerate() {
        let mut child = build(&TABLE, c).display_order(i);
        if let Some(group) = c["group"].as_str() {
            child = child.next_help_heading(group.to_owned());
        }
        cmd = cmd.subcommand(child);
    }
    cmd.args(
        entries(&TABLE, "globals")
            .iter()
            .map(|o| option(o, "globals")),
    )
}
