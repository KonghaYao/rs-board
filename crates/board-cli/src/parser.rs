//! Clap owns tokenization, option arity, aliases, subcommands and positionals.
//! A prefix can contain local flags before we know which command owns them.
use super::*;
use clap::{
    ArgMatches,
    error::{ContextKind, ErrorKind},
};

fn prefix(mut command: Command, extra: impl Iterator<Item = Arg>) -> Command {
    for arg in extra {
        if !command.get_arguments().any(|a| a.get_id() == arg.get_id()) {
            command = command.arg(arg.hide(true));
        }
    }
    command
}

// Never mark these flags global: clap propagates global matches back to the
// parent, losing the relative order of occurrences across command boundaries.
fn parser() -> Command {
    let options = CLI
        .get_subcommands()
        .flat_map(|c| std::iter::once(c).chain(c.get_subcommands()))
        .flat_map(Command::get_arguments)
        .filter(|a| a.get_long().is_some())
        .cloned();
    let mut root = prefix(CLI.clone(), options);
    for c in CLI.get_subcommands().filter(|c| c.has_subcommands()) {
        root = root.mut_subcommand(c.get_name(), |parent| {
            prefix(
                parent,
                c.get_subcommands()
                    .flat_map(Command::get_arguments)
                    .filter(|a| a.get_long().is_some())
                    .cloned(),
            )
        });
    }
    root
}
static PARSER: LazyLock<Command> = LazyLock::new(parser);
// Relax required arguments only when reconstructing diagnostics or displaying
// help. clap discards an incomplete nested subcommand with ignore_errors alone.
fn relaxed(cmd: Command) -> Command {
    let mut cmd = cmd
        .subcommand_required(false)
        .mut_args(|a| a.required(false))
        .mut_subcommands(relaxed);
    // Capture the old `inbox <source> [channel]` syntax for the migration
    // hint, including options after the unknown name. Never used for dispatch.
    if cmd.get_name() == "inbox" {
        cmd = cmd.arg(Arg::new("pos:legacy").num_args(1..).hide(true));
    }
    cmd
}
static PARTIAL: LazyLock<Command> = LazyLock::new(|| relaxed(PARSER.clone()).ignore_errors(true));

// These lexical exceptions predate clap: an unqualified mention doesn't eat
// the next channel, and opaque download IDs can look like short clusters.
fn normalize(raw: &[String]) -> Vec<String> {
    let mut words = Vec::with_capacity(raw.len());
    let mut input = raw.iter().peekable();
    while let Some(word) = input.next() {
        if word == "--" {
            // Only a separator before the command is redundant. Let clap
            // distinguish option values from command names in that prefix.
            if PARTIAL
                .clone()
                .try_get_matches_from(&words)
                .is_ok_and(|m| m.subcommand().is_none())
            {
                continue;
            }
            words.push(word.clone());
            words.extend(input.cloned());
            break;
        }
        if word == "--mentions"
            && let Some(v) =
                input.next_if(|s| *s == "me" || (!s.starts_with('-') && s.contains('@')))
        {
            words.push(format!("{word}={v}"));
        } else {
            words.push(word.clone())
        }
    }
    words
}

/// Use partial clap matches for the host's refusal check, even when a command
/// is incomplete or has an invalid option. Return the canonical static name.
pub fn command_word(argv: &[String]) -> Option<&'static str> {
    let mut words = normalize(argv);
    let lookup = |words: &[String]| {
        let matches = PARTIAL.clone().try_get_matches_from(words).ok()?;
        CLI.find_subcommand(matches.subcommand_name()?)
            .map(Command::get_name)
    };
    if let Some(id) = lookup(&words) {
        return Some(id);
    }
    // Ignore unrecognized prefix switches only for the host probe. In a
    // malformed cluster (-an 1 delete), clap still decides the arity of -n.
    let shorts = PARSER
        .get_arguments()
        .filter_map(Arg::get_short)
        .collect::<Vec<_>>();
    for word in words
        .iter_mut()
        .take_while(|w| w.starts_with('-') && *w != "--")
    {
        if let Some(long) = word.strip_prefix("--") {
            let key = long.split('=').next().unwrap();
            if !PARSER.get_arguments().any(|a| a.get_long() == Some(key)) {
                word.clear();
            }
        } else if word.len() > 1 {
            let tail = word[1..].trim_start_matches(|ch| !shorts.contains(&ch));
            if tail.is_empty() {
                word.clear()
            } else if tail.len() + 1 != word.len() {
                *word = format!("-{tail}")
            }
        }
    }
    words.retain(|w| !w.is_empty());
    lookup(&words)
}

fn collect(a: &mut Args, mut m: &ArgMatches) {
    loop {
        let mut flags = vec![];
        for id in m.ids() {
            let key = id.as_str();
            let values = m.get_many::<String>(key).into_iter().flatten();
            for (index, value) in m.indices_of(key).into_iter().flatten().zip(values) {
                if key.starts_with("pos:") {
                    a.pos.push(value.clone());
                } else {
                    flags.push((index, (key.to_owned(), value.clone())));
                }
            }
        }
        flags.sort_unstable_by_key(|p| p.0);
        a.flags.extend(flags.into_iter().map(|(_, f)| f));
        let Some((id, child)) = m.subcommand() else {
            break;
        };

        if a.cmd.is_empty() {
            a.cmd = id.into()
        } else {
            a.sub = id.into()
        }
        m = child;
    }
}

fn diagnostic(error: clap::Error, a: &Args) -> Fault {
    let context = |k| error.get(k).map(|v| v.to_string()).unwrap_or_default();
    let bad = context(ContextKind::InvalidArg);
    let key = bad.split_whitespace().next().unwrap_or_default();
    if error.kind() == ErrorKind::UnknownArgument
        && !a.cmd.is_empty()
        && bad.starts_with('-')
        && a.raw.iter().skip_while(|s| *s != "--").any(|s| s == &bad)
    {
        let c = CLI.find_subcommand(&a.cmd).unwrap();
        return usage_errors::arity(a, &usage(c, c.find_subcommand(&a.sub)), false);
    }
    match error.kind() {
        ErrorKind::InvalidSubcommand => {
            usage_errors::command(a, &context(ContextKind::InvalidSubcommand))
        }
        ErrorKind::UnknownArgument if bad.starts_with('-') => {
            let token = a
                .raw
                .iter()
                .find(|s| s.split('=').next() == Some(&bad))
                .map_or(bad.as_str(), String::as_str);
            usage_errors::option(a, token)
        }
        ErrorKind::UnknownArgument if a.cmd.is_empty() || a.cmd == "hooks" => {
            usage_errors::command(a, &bad)
        }
        ErrorKind::TooManyValues => {
            Fault::new("invalid_arguments", format!("{key} takes no value"), 2)
        }
        ErrorKind::InvalidValue if context(ContextKind::InvalidValue).is_empty() => {
            Fault::new("invalid_arguments", format!("{key} needs a value"), 2)
        }
        _ => Fault::new("invalid_arguments", error.to_string().trim(), 2),
    }
}

pub(super) fn parse(a: &mut Args) -> Result<()> {
    let mut words = normalize(&a.raw);
    let mut parser = PARSER.clone();
    let mut result = parser.try_get_matches_from_mut(&words);
    // Help and version bypass required positionals but still validate options.
    // On errors recover the parsed prefix for vb's contextual diagnostics.
    if let Err(error) = result {
        let partial = PARTIAL.clone().try_get_matches_from(&words)?;
        collect(a, &partial);

        if a.cmd == "inbox"
            && a.sub.is_empty()
            && let Some(name) = a.arg(0)
        {
            return Err(usage_errors::command(a, name).into());
        }
        if a.cmd == "download"
            && a.pos.is_empty()
            && error.kind() == ErrorKind::UnknownArgument
            && let Some(id) = words
                .iter_mut()
                .skip_while(|s| *s != "download")
                .find(|s| s.starts_with('-') && !s.starts_with("--") && s.len() > 5)
        {
            id.insert(0, '\u{1f}');
            result = parser.try_get_matches_from_mut(&words);
            a.flags.clear();
            a.pos.clear();
            a.cmd.clear();
            a.sub.clear();
        } else {
            return recover(a, error, &partial);
        }
    }
    let m = result.map_err(|e| diagnostic(e, a))?;
    collect(a, &m);
    if a.cmd == "download"
        && let Some(id) = a.pos.first_mut()
        && id.starts_with("\u{1f}-")
    {
        id.remove(0);
    }
    validate(a, &m)
}

fn recover(a: &mut Args, error: clap::Error, partial: &ArgMatches) -> Result<()> {
    use ErrorKind::*;
    if a.cmd.is_empty() {
        return Err(diagnostic(error, a).into());
    }
    if a.cmd == "tasks" && partial.try_contains_id("claim").unwrap_or(false) {
        return Err(misplaced_claim().into());
    }
    if a.has("help")
        && matches!(
            error.kind(),
            MissingRequiredArgument | MissingSubcommand | UnknownArgument | InvalidSubcommand
        )
        && !error
            .get(ContextKind::InvalidArg)
            .is_some_and(|v| v.to_string().starts_with('-'))
    {
        return validate(a, partial);
    }
    let c = CLI.find_subcommand(&a.cmd).unwrap();
    match error.kind() {
        MissingSubcommand => return Err(usage_errors::command(a, "").into()),
        InvalidSubcommand if a.sub.is_empty() => {
            let token = error
                .get(ContextKind::InvalidSubcommand)
                .unwrap()
                .to_string();
            a.pos.push(token.clone());
            return Err(usage_errors::command(a, &token).into());
        }
        UnknownArgument
            if !error
                .get(ContextKind::InvalidArg)
                .is_some_and(|x| x.to_string().starts_with('-')) =>
        {
            let token = error.get(ContextKind::InvalidArg).unwrap().to_string();
            a.pos.push(token);
        }
        MissingRequiredArgument => {}
        _ => return Err(diagnostic(error, a).into()),
    }
    validate(a, partial)?;
    if !a.has("help") && !a.has("version") && a.cmd != "typing" {
        let sub = c.find_subcommand(&a.sub);
        return Err(usage_errors::arity(
            a,
            &usage(c, sub),
            error.kind() == MissingRequiredArgument,
        )
        .into());
    }
    Ok(())
}

fn misplaced_claim() -> Fault {
    Fault::new("invalid_arguments", "Put --claim after tasks.", 2)
}
fn validate(a: &mut Args, m: &ArgMatches) -> Result<()> {
    if m.try_contains_id("claim").unwrap_or(false) && a.cmd == "tasks" {
        return Err(misplaced_claim().into());
    }
    if a.cmd == "help" {
        let mut target = std::mem::take(&mut a.pos);
        target.insert(0, "--help".into());
        let page = Args::parse(target)?;
        a.cmd = page.cmd;
        a.sub = page.sub;
        a.pos = page.pos;
        a.flags.extend(page.flags);
        return Ok(());
    }
    if a.cmd.is_empty() {
        a.flags.push(("help".into(), String::new()));
        return Ok(());
    }
    let c = CLI.find_subcommand(&a.cmd).unwrap();
    let sub = c.find_subcommand(&a.sub);
    let active = sub.unwrap_or(c);
    for (k, _) in &a.flags {
        if a.cmd != "grants" && !active.get_arguments().any(|o| o.get_long() == Some(k)) {
            return Err(usage_errors::option(a, &format!("--{k}")).into());
        }
    }
    if a.has("help")
        && a.cmd == "sources"
        && a.pos.len() == 1
        && a.sub.is_empty()
        && let Some(sc) = c.find_subcommand(&a.pos[0])
    {
        a.sub = sc.get_name().into();
        a.pos.clear();
    }
    if a.has("help") || a.has("version") {
        return Ok(());
    }
    if a.cmd == "tasks" && a.sub.is_empty() {
        usage_errors::task(a)?;
    }
    if a.cmd == "tasks" && a.sub == "run" {
        let n = a
            .raw
            .iter()
            .position(|s| s == "--")
            .map_or(0, |i| a.raw.len() - i - 1);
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
        if a.pos.len() == n {
            return Err(usage_errors::arity(a, "tasks run", true).into());
        }
        if a.pos.len() != n + 1
            || !m
                .subcommand()
                .unwrap()
                .1
                .subcommand()
                .unwrap()
                .1
                .contains_id("pos:cmd")
        {
            return Err(Fault::new(
                "invalid_arguments",
                "tasks run takes one task or channel before --.",
                2,
            )
            .into());
        }
    }
    if sub.is_none() {
        let unknown = match a.cmd.as_str() {
            "inbox" | "grants" | "schemas" | "projects" => a.arg(0),
            "sources" => a.arg(1),
            "channels" | "tasks" if a.pos.len() > 1 => a.arg(0),
            "hooks" => Some(a.arg(0).unwrap_or_default()),
            _ => None,
        };
        if let Some(token) = unknown {
            return Err(usage_errors::command(a, token).into());
        }
        if let Some(default) = default_sub(c) {
            a.sub = default.get_name().into();
        }
    }
    Ok(())
}
