//! The command line.
mod args;
mod run;
mod show;

use crate::error::failure;
use args::{Cli, Global};
use clap::Parser;
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};

/// What a command has to say, for programs and for people.
pub(crate) struct Reply {
    value: Value,
    text: String,
    code: i32,
}
impl Reply {
    fn new(value: Value, text: impl Into<String>) -> Self {
        Self { value, text: text.into(), code: 0 }
    }
}

/// Run the command line of this process and return its exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    // `mvc git` has its own arguments. Find it behind the global options.
    if let Some(at) = git_at(&args) {
        let mut front = args[..at].to_vec();
        front.push("version".into());
        return match Cli::try_parse_from(front) {
            Ok(cli) => {
                apply(&cli.global);
                match crate::git::run(&args[at + 1..]) {
                    Ok(()) => 0,
                    Err(e) => report(&e, cli.global.json),
                }
            }
            Err(e) => usage(&e, false),
        };
    }
    match Cli::try_parse() {
        Ok(cli) if matches!(cli.command, args::Command::Batch { .. }) => batch(cli),
        Ok(cli) => one(cli),
        Err(e) => usage(&e, args.iter().any(|a| a == "--json")),
    }
}

fn git_at(args: &[String]) -> Option<usize> {
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "git" => return Some(i),
            "--song" | "-S" | "--agent" | "--model" | "--thread" | "--author" => i += 2,
            a if a.starts_with('-') => i += 1,
            _ => return None,
        }
    }
    None
}

fn usage(error: &clap::Error, json: bool) -> i32 {
    let help = !error.use_stderr();
    if json && !help {
        let text = error.to_string();
        let message = text.lines().next().unwrap_or_default().trim_start_matches("error: ");
        emit(&json!({"error": {"kind": "usage", "message": message}}).to_string());
    } else {
        let _ = error.print();
    }
    if help { 0 } else { 2 }
}

/// Global options become the settings of this process.
fn apply(global: &Global) {
    if let Some(song) = &global.song {
        crate::workspace::set_song(Some(song.clone()))
    }
    let pairs = [
        ("MVC_AGENT", &global.agent),
        ("MVC_MODEL", &global.model),
        ("MVC_THREAD", &global.thread),
        ("MVC_AUTHOR", &global.author),
    ];
    for (name, value) in pairs {
        if let Some(value) = value {
            // SAFETY: this runs before any other thread exists.
            unsafe { std::env::set_var(name, value) }
        }
    }
}

fn one(cli: Cli) -> i32 {
    apply(&cli.global);
    let json = cli.global.json;
    match run::run(cli.command) {
        Ok(reply) => {
            if json {
                emit(&reply.value.to_string())
            } else if !reply.text.is_empty() {
                emit(reply.text.trim_end_matches('\n'))
            }
            reply.code
        }
        Err(e) => report(&e, json),
    }
}

/// Write a line. A closed pipe, as with `mvc log | head`, ends quietly.
fn emit(text: &str) {
    let mut out = std::io::stdout().lock();
    if out.write_all(text.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush()).is_err() {
        std::process::exit(0)
    }
}

fn error_value(error: &anyhow::Error) -> (Value, i32) {
    let found = failure(error);
    let kind = found.map_or("error", |f| f.kind.name());
    (json!({"error": {"kind": kind, "message": format!("{error:#}")}}), found.map_or(1, |f| f.kind.code()))
}
fn report(error: &anyhow::Error, json: bool) -> i32 {
    let (value, code) = error_value(error);
    if json {
        emit(&value.to_string())
    } else {
        let bold = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let (a, b) = if bold { ("\x1b[31m", "\x1b[0m") } else { ("", "") };
        eprintln!("{a}mvc:{b} {error:#}");
    }
    code
}

/// Run many commands in one process, one per line of standard input.
fn batch(cli: Cli) -> i32 {
    apply(&cli.global);
    let args::Command::Batch { keep_going } = cli.command else { return 2 };
    let mut worst = 0;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return 1 };
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words = if line.starts_with('[') { serde_json::from_str::<Vec<String>>(line).ok() } else { words(line) };
        let parsed = match words {
            Some(words) => Cli::try_parse_from(std::iter::once("mvc".to_owned()).chain(words)),
            None => Err(clap::Error::raw(clap::error::ErrorKind::InvalidValue, "Unbalanced quotes or invalid JSON\n")),
        };
        let code = match parsed {
            Ok(inner) if matches!(inner.command, args::Command::Batch { .. }) => {
                emit(&json!({"error": {"kind": "usage", "message": "A batch cannot start another"}}).to_string());
                2
            }
            Ok(mut inner) => {
                inner.global.json |= cli.global.json;
                one(inner)
            }
            Err(e) => usage(&e, cli.global.json),
        };
        worst = worst.max(code);
        if code != 0 && !keep_going {
            break;
        }
    }
    worst
}

/// Split a line into words, with double or single quotes around spaces.
fn words(line: &str) -> Option<Vec<String>> {
    let mut found = vec![];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, c) if c.is_whitespace() => found.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    found.extend(word);
    quote.is_none().then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn arguments_are_consistent() {
        Cli::command().debug_assert()
    }
    #[test]
    fn quoted_words() {
        assert_eq!(words(r#"commit -m "A \"new\" hook" '' x"#).unwrap(), ["commit", "-m", "A \"new\" hook", "", "x"]);
        assert!(words("commit -m \"open").is_none());
    }
    #[test]
    fn git_keeps_its_arguments() {
        let args = |line: &str| words(line).unwrap();
        assert_eq!(git_at(&args("mvc --song x.vibe git save -m hi")), Some(3));
        assert_eq!(git_at(&args("mvc switch git")), None);
    }
}
