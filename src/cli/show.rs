//! Text for people.
use crate::{
    diff::{Change, Op},
    history::{Node, parents},
    json::text,
    keys::plain,
    merge::{Conflict, Reason},
    ops::{Done, author_name},
};
use serde_json::Value;
use std::{collections::HashMap, io::IsTerminal, sync::LazyLock};

static COLOR: LazyLock<bool> =
    LazyLock::new(|| std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none());

pub fn paint(code: &str, text: &str) -> String {
    if *COLOR && !text.is_empty() { format!("\x1b[{code}m{text}\x1b[0m") } else { text.into() }
}
pub fn dim(text: &str) -> String {
    paint("2", text)
}
pub fn bold(text: &str) -> String {
    paint("1", text)
}
/// Text from a song or a checkpoint cannot control the terminal.
pub fn safe(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}
pub fn count(n: usize, name: &str) -> String {
    format!("{n} {name}{}", if n == 1 { "" } else { "s" })
}
pub fn short(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}
pub fn when(time: &str) -> String {
    time.get(..16).unwrap_or(time).replace('T', " ")
}

pub fn change(c: &Change) -> String {
    let (mark, color) = match c.op {
        Op::Added => ("+", "32"),
        Op::Removed => ("-", "31"),
        Op::Changed => ("~", "33"),
        Op::Moved => (">", "36"),
    };
    let detail = safe(&c.detail());
    let detail = if detail.is_empty() { detail } else { format!("  {}", dim(&detail)) };
    format!("{} {}{detail}", paint(color, mark), safe(&c.label))
}
pub fn changes(all: &[Change], indent: &str) -> String {
    all.iter().map(|c| format!("{indent}{}\n", change(c))).collect()
}
/// One line for each track or song field.
pub fn stat(all: &[Change]) -> String {
    let mut rows: Vec<(String, [usize; 4])> = vec![];
    for c in all {
        let name = c.label.split(" / ").next().unwrap_or_default().to_owned();
        let at = rows.iter().position(|(n, _)| *n == name).unwrap_or_else(|| {
            rows.push((name, [0; 4]));
            rows.len() - 1
        });
        rows[at].1[c.op as usize] += 1
    }
    let width = rows.iter().map(|(n, _)| n.chars().count()).max().unwrap_or(0).min(40);
    rows.iter()
        .map(|(name, n)| {
            let parts: Vec<String> = ["added", "removed", "changed", "moved"]
                .iter()
                .zip(n)
                .filter(|(_, n)| **n > 0)
                .map(|(word, n)| format!("{n} {word}"))
                .collect();
            format!("{:width$}  {}\n", safe(name), parts.join(", "))
        })
        .collect()
}

pub fn line(hash: &str, node: &Value, labels: &HashMap<&str, Vec<String>>) -> String {
    let names = labels
        .get(hash)
        .map(|l| format!("  {}", paint("32", &format!("({})", safe(&l.join(", "))))))
        .unwrap_or_default();
    let summary = text(node, "summary");
    let summary = if summary.is_empty() { "No summary" } else { summary };
    format!(
        "{}  {}  {}  {}{names}",
        paint("33", short(hash)),
        dim(&when(text(node, "time"))),
        safe(&author_name(&node["author"])),
        safe(summary)
    )
}

/// Lines that show how versions split and join.
pub fn graph(nodes: &[Node], mut describe: impl FnMut(&Node) -> String) -> String {
    let mut lanes: Vec<Option<String>> = vec![];
    let mut out = String::new();
    let row = |lanes: &[Option<String>], at: Option<usize>| -> Vec<char> {
        let cell = |(i, lane): (usize, &Option<String>)| match lane {
            _ if at == Some(i) => ['*', ' '],
            Some(_) => ['|', ' '],
            None => [' ', ' '],
        };
        lanes.iter().enumerate().flat_map(cell).collect()
    };
    // Join lanes to the one at `at`, with a line across the lanes between.
    let link = |out: &mut String, lanes: &[Option<String>], at: usize, joined: &[(usize, bool)], opens: bool| {
        let mut cells = row(lanes, None);
        let across = if opens { '-' } else { '_' };
        for (lane, keep) in joined {
            let (from, to, end) = match *lane > at {
                true => (at * 2 + 1, lane * 2 - 1, if opens { '\\' } else { '/' }),
                false => (lane * 2 + 1, at * 2 - 1, if opens { '/' } else { '\\' }),
            };
            cells[from..=to].iter_mut().filter(|c| **c == ' ').for_each(|c| *c = across);
            cells[if *lane > at { to } else { from }] = end;
            if !keep {
                cells[lane * 2] = ' '
            }
        }
        *out += cells.iter().collect::<String>().trim_end();
        out.push('\n')
    };
    for node in nodes {
        let (hash, value) = node;
        let mine: Vec<usize> = (0..lanes.len()).filter(|i| lanes[*i].as_ref() == Some(hash)).collect();
        let at = mine.first().copied().or_else(|| lanes.iter().position(Option::is_none)).unwrap_or(lanes.len());
        // Lanes that waited for the same checkpoint end here.
        if mine.len() > 1 {
            let ended: Vec<_> = mine[1..].iter().map(|i| (*i, false)).collect();
            link(&mut out, &lanes, at, &ended, false);
            mine[1..].iter().for_each(|i| lanes[*i] = None)
        }
        if at == lanes.len() {
            lanes.push(None)
        }
        lanes[at] = Some(hash.clone());
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        let line: String = row(&lanes, Some(at)).into_iter().collect();
        out += &format!("{} {}\n", line, describe(node));
        let mut all = parents(value);
        lanes[at] = all.next().map(String::from);
        let mut opened = vec![];
        for parent in all.map(String::from).collect::<Vec<_>>() {
            // Another version may be waiting for the same checkpoint already.
            if let Some(lane) = lanes.iter().position(|l| l.as_ref() == Some(&parent)) {
                opened.push((lane, true));
                continue;
            }
            let free = (at + 1..lanes.len()).find(|i| lanes[*i].is_none()).unwrap_or(lanes.len());
            if free == lanes.len() {
                lanes.push(None)
            }
            lanes[free] = Some(parent);
            opened.push((free, false))
        }
        if !opened.is_empty() {
            opened.retain(|(lane, _)| *lane != at);
            link(&mut out, &lanes, at, &opened, true)
        }
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
    }
    out
}

fn say(value: &Value) -> String {
    let text = match value {
        Value::Null => "nothing".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => plain(n.as_f64().unwrap_or_default()),
        Value::Array(items) if items.iter().all(|v| v.get("start").is_some()) && !items.is_empty() => {
            items.iter().map(say).collect::<Vec<_>>().join(" and ")
        }
        v if v.get("start").is_some() && v.get("length").is_some() => {
            let (start, length) = (v["start"].as_f64().unwrap_or(0.), v["length"].as_f64().unwrap_or(0.));
            format!("{:?} at beats {} to {}", text(v, "name"), plain(start), plain(start + length))
        }
        v => v.to_string(),
    };
    let text = safe(&text);
    if text.chars().count() > 90 { text.chars().take(87).chain("...".chars()).collect() } else { text }
}
pub fn conflict(c: &Conflict) -> String {
    let what = match c.reason {
        Reason::Value => "changed on both sides",
        Reason::Removed => "removed on one side and changed on the other",
        Reason::Overlap => "clips from both sides overlap",
    };
    format!(
        "{} {}  {}\n    ours:   {}\n    theirs: {}\n    {}\n",
        paint("31", "!"),
        bold(&safe(&c.label)),
        dim(what),
        say(&c.ours),
        say(&c.theirs),
        dim(&c.key)
    )
}

pub fn done(d: &Done) -> String {
    let version = d.version.as_deref().map(safe).unwrap_or_default();
    let id = d.id.as_deref().map(short).unwrap_or_default();
    let mut out = match d.result {
        "committed" => format!("[{version} {}] {}", paint("33", id), safe(&d.summary)),
        "unchanged" => "Nothing changed".into(),
        "up_to_date" => format!("{version} is already up to date"),
        "clean" => format!("No conflicts. {version} would change: {}", safe(&d.summary)),
        "conflicts" => {
            let mut out = String::new();
            if !d.conflicts.is_empty() {
                out += &format!("{} with {}\n", count(d.conflicts.len(), "conflict"), safe(&d.summary));
                out.extend(d.conflicts.iter().map(conflict));
            }
            if let Some(problem) = &d.problem {
                out += &format!("The combined song breaks a rule: {}\n", safe(problem));
            }
            out
        }
        "done" if d.id.is_some() => format!("[{version} {}] {}", paint("33", id), safe(&d.summary)),
        "done" => "The song file is up to date with both sides".into(),
        "undone" => format!("Undid {}. mvc redo repeats it.", d.summary),
        "redone" => format!("Repeated {}", d.summary),
        "switched" => format!("Now on {version}"),
        "restored" => "The song file was restored. mvc undo brings back what it held.".into(),
        "aborted" => format!("Stopped. {version} and the song are as they were."),
        "stashed" => format!("Put aside as {version}: {}", safe(&d.summary)),
        word => {
            let mut word = word.to_owned();
            word[..1].make_ascii_uppercase();
            format!(
                "{word} {version}{}",
                if id.is_empty() { String::new() } else { format!(" at {}", paint("33", id)) }
            )
        }
    };
    for copy in &d.behind {
        out += &format!("\n{copy} is behind {version}. Run mvc update there.")
    }
    out
}
