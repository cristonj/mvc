use super::{
    Reply,
    args::*,
    show::{self, bold, count, dim, paint, safe, short, when},
};
use crate::{
    bisect, check,
    diff::{self, Change},
    edit,
    error::{fail, need},
    history,
    json::{self, number, text},
    keys::{self, covers, plain},
    log,
    merge::Side,
    midi,
    ops::{self, Commit, Dirty, Done, Merge, Replay, Replayed, author_name},
    remote, request, song,
    store::{self, Store},
    workspace::{self, Workspace},
};
use anyhow::{Context, Result};
use clap::CommandFactory;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn open() -> Result<Workspace> {
    Workspace::find(None::<&Path>)
}
fn finished(done: Done) -> Result<Reply> {
    let code = if done.result == "conflicts" { 3 } else { 0 };
    let mut text = show::done(&done);
    if code == 3 {
        text +=
            "\nSettle them with mvc resolve KEY --ours, --theirs or --both, then run mvc continue. mvc abort gives up."
    }
    Ok(Reply { value: serde_json::to_value(&done)?, text, code })
}
/// The same, for a merge that keeps no unfinished state behind.
fn tried(done: Done, dry_run: bool) -> Result<Reply> {
    let mut reply = finished(done)?;
    if reply.code == 3 {
        let cut = reply.text.rfind("\nSettle").unwrap_or(reply.text.len());
        reply.text.truncate(cut);
        if !dry_run {
            reply.text += "\nNothing was changed. Run it again with --resolve KEY=SIDE for each conflict, or with -X."
        }
    }
    Ok(reply)
}

fn side(prefer: Option<Prefer>) -> Option<Side> {
    prefer.map(|p| match p {
        Prefer::Ours => Side::Ours,
        Prefer::Theirs => Side::Theirs,
        Prefer::Both => Side::Both,
    })
}
fn merge_options(args: MergeArgs) -> Result<Merge> {
    let mut choices = crate::merge::Choices::new();
    for typed in args.resolve {
        let Some((key, value)) = typed.rsplit_once('=') else {
            fail!(Usage, "Write --resolve KEY=SIDE, not {typed:?}")
        };
        let value = Value::from(value);
        let side = match Side::from_json(&value) {
            Some(side) => side,
            None => Side::Value(json::parse(value.as_str().unwrap_or_default().as_bytes())?),
        };
        choices.insert(key.into(), side);
    }
    Ok(Merge {
        summary: args.message,
        squash: args.squash,
        prefer: side(args.prefer),
        choices,
        dry_run: args.dry_run,
        ..Merge::default()
    })
}
fn replayed(args: ReplayArgs) -> Replayed {
    Replayed {
        only: args.only,
        mainline: args.mainline,
        no_commit: args.no_commit,
        prefer: side(args.prefer),
        summary: args.message,
    }
}
/// The song at a checkpoint, or in the file.
fn root_of(ws: &Workspace, typed: Option<&str>) -> Result<String> {
    match typed {
        Some(t) => ws.store.root(&ws.find_checkpoint(t)?),
        None => ws.current_root()?.context("There is no song yet"),
    }
}
fn list_changes(changes: &[Change]) -> Reply {
    let text = if changes.is_empty() { "No differences".into() } else { show::changes(changes, "") };
    Reply::new(json!({ "changes": changes }), text)
}

pub fn run(command: Command) -> Result<Reply> {
    Ok(match command {
        Command::Init { file, message } => init(file, message)?,
        Command::Clone { source, file, version } => {
            let bundle = source.is_file()
                && !source
                    .with_file_name(format!("{}-versions", source.file_name().unwrap_or_default().to_string_lossy()))
                    .exists();
            let folder = if bundle { Some(remote::unbundle(&source)?) } else { None };
            let ws = remote::clone(folder.as_ref().map_or(source.as_path(), |f| f.path()), &file, version.as_deref())?;
            if bundle {
                // The unpacked bundle is about to disappear.
                remote::remove(&ws.store, "origin")?
            }
            let version = ws.version()?;
            Reply::new(
                json!({"file": ws.file, "version": version}),
                format!("{} is on {}", ws.file.display(), safe(&version)),
            )
        }
        Command::Status => status(&open()?)?,
        Command::Outline { checkpoint } => outline(&open()?, checkpoint.as_deref())?,
        Command::Commit { message, only, amend, allow_empty } => {
            let ws = open()?;
            finished(ops::commit(&ws, &Commit { summary: message, only, amend, allow_empty })?)?
        }
        Command::Diff { checkpoints, only, stat, exit_code } => {
            let changes = compare(&open()?, &checkpoints, &only)?;
            let mut reply = list_changes(&changes);
            if stat && !changes.is_empty() {
                reply.text = show::stat(&changes)
            }
            reply.code = i32::from(exit_code && !changes.is_empty());
            reply
        }
        Command::Log { portable: true, .. } => {
            let value = log::derive(&open()?.store)?;
            let text = log::pretty(&value)?;
            Reply::new(value, text)
        }
        Command::Log { file: Some(file), .. } => log_file(&file)?,
        Command::Log {
            checkpoints, count, all, graph, first_parent, only, grep, by, since, until, changes, ..
        } => {
            let filter = Filter { only, grep, by, since, until };
            history_list(&open()?, &checkpoints, count, all, graph, first_parent, filter, changes)?
        }
        Command::Show { checkpoint, full } => show_checkpoint(&open()?, &checkpoint, full)?,
        Command::Blame { key, from } => {
            let ws = open()?;
            let tip = ws.find_checkpoint(&from)?;
            let key = key.map(|k| keys::resolve(&ws.store, &[&ws.store.root(&tip)?], &k)).transpose()?;
            let rows = history::blame(&ws.store, &tip, key.as_deref())?;
            let text = rows
                .iter()
                .map(|r| {
                    format!(
                        "{}  {}  {}  {}  {}\n",
                        paint("33", short(text(r, "id"))),
                        dim(&when(text(r, "time"))),
                        safe(&author_name(&r["author"])),
                        bold(&safe(text(r, "label"))),
                        dim(&safe(text(r, "summary")))
                    )
                })
                .collect::<String>();
            Reply::new(json!({ "parts": rows }), text)
        }
        Command::Branch { name, at, delete, rename, recover, deleted, force } => {
            let ws = open()?;
            if !delete.is_empty() {
                let done = delete.iter().map(|n| ops::delete_version(&ws, n, force)).collect::<Result<Vec<_>>>()?;
                several(done)?
            } else if let [from, to] = rename.as_slice() {
                finished(ops::rename_version(&ws, from, to)?)?
            } else if let Some(old) = recover {
                finished(ops::recover_version(&ws, &old, name.as_deref())?)?
            } else if let Some(name) = name {
                finished(ops::create_name(&ws, &name, &at, false, force)?)?
            } else {
                branches(&ws, deleted)?
            }
        }
        Command::Switch { version, create, from, carry, discard } => {
            let dirty = match (carry, discard) {
                (true, _) => Dirty::Carry,
                (_, true) => Dirty::Discard,
                _ => Dirty::Refuse,
            };
            finished(ops::switch(&open()?, &version, create.then_some(from.as_str()), dirty)?)?
        }
        Command::Tag { name, at, delete, force } => {
            let ws = open()?;
            if !delete.is_empty() {
                several(delete.iter().map(|n| ops::delete_tag(&ws, n)).collect::<Result<Vec<_>>>()?)?
            } else if let Some(name) = name {
                finished(ops::create_name(&ws, &name, &at, true, force)?)?
            } else {
                let refs = ws.store.refs()?;
                let mut text = String::new();
                let mut rows = vec![];
                for (name, hash) in store::names(&refs, "tag/") {
                    let node = ws.store.checkpoint(hash)?;
                    text += &format!(
                        "{}  {}  {}\n",
                        bold(&safe(name)),
                        paint("33", short(hash)),
                        safe(self::text(&node, "summary"))
                    );
                    rows.push(json!({"name": name, "id": hash, "summary": node["summary"], "time": node["time"]}))
                }
                Reply::new(json!({ "tags": rows }), text)
            }
        }
        Command::Merge { versions, into, merge, no_ff, ff_only, only } => {
            let ws = open()?;
            let elsewhere = into.as_ref().is_some_and(|i| ws.version().is_ok_and(|v| v != *i));
            let options = Merge { into, no_forward: no_ff, forward_only: ff_only, only, ..merge_options(merge)? };
            let done = ops::merge_versions(&ws, &versions, &options)?;
            if elsewhere || options.dry_run { tried(done, options.dry_run)? } else { finished(done)? }
        }
        Command::MergeBase { a, b } => {
            let ws = open()?;
            let found = history::merge_bases(&ws.store, &ws.find_checkpoint(&a)?, &ws.find_checkpoint(&b)?)?;
            let code = i32::from(found.is_empty());
            Reply { text: found.join("\n"), value: json!({ "bases": found }), code }
        }
        Command::Conflicts => conflicts(ops::conflicts(&open()?)?)?,
        Command::Resolve { keys, ours, theirs, base, both, keep, value, all } => {
            let side = match (ours, theirs, base, both, keep, value) {
                (true, ..) => Side::Ours,
                (_, true, ..) => Side::Theirs,
                (_, _, true, ..) => Side::Base,
                (_, _, _, true, ..) => Side::Both,
                (_, _, _, _, true, _) => Side::Keep,
                (.., Some(v)) => Side::Value(json::parse(v.as_bytes())?),
                _ => fail!(Usage, "Say how, with --ours, --theirs, --base, --both, --keep or --value JSON"),
            };
            need!(all != !keys.is_empty(), Usage, "Name conflicts, or use --all");
            let answers: Vec<_> = keys.into_iter().map(|k| (k, side.clone())).collect();
            conflicts(ops::resolve(&open()?, &answers, all.then_some(side))?)?
        }
        Command::Continue { use_file } => finished(ops::proceed(&open()?, use_file)?)?,
        Command::Abort => finished(ops::abort(&open()?)?)?,
        Command::Update { prefer } => finished(ops::update(&open()?, side(prefer))?)?,
        Command::Revert { checkpoints, replay } => {
            finished(ops::replay(&open()?, Replay::Revert, &checkpoints, &replayed(replay))?)?
        }
        Command::CherryPick { checkpoints, replay } => {
            finished(ops::replay(&open()?, Replay::Pick, &checkpoints, &replayed(replay))?)?
        }
        Command::Rebase { onto, prefer } => finished(ops::rebase(&open()?, &onto, side(prefer))?)?,
        Command::Restore { keys, from } => finished(ops::restore(&open()?, &from, &keys)?)?,
        Command::Reset { checkpoint, soft } => finished(ops::reset(&open()?, &checkpoint, soft)?)?,
        Command::Stash { action } => stash(&open()?, action)?,
        Command::Undo { id } => finished(ops::undo(&open()?, false, id.as_deref())?)?,
        Command::Redo { id } => finished(ops::undo(&open()?, true, id.as_deref())?)?,
        Command::Journal { count } => {
            let rows = open()?.store.journal()?;
            let rows: Vec<Value> = rows.into_iter().rev().take(count).collect();
            let text = rows
                .iter()
                .map(|r| {
                    let names: Vec<_> = r["names"].as_object().into_iter().flatten().map(|(k, _)| safe(k)).collect();
                    let copy = text(r, "copy");
                    let copy = if copy.is_empty() { String::new() } else { format!("  in {}", safe(copy)) };
                    format!(
                        "{}  {}  {}  {}{copy}\n",
                        paint("33", short(text(r, "id"))),
                        dim(&when(text(r, "time"))),
                        text(r, "command"),
                        names.join(", ")
                    )
                })
                .collect::<String>();
            Reply::new(json!({ "journal": rows }), text)
        }
        Command::Bisect { action } => run_bisect(&open()?, action)?,
        Command::Work { action } => work(action)?,
        Command::Pr { action } => pr(&open()?, action)?,
        Command::Get { key, from } => {
            let ws = open()?;
            let root = root_of(&ws, from.as_deref())?;
            let song = song::nested(&ws.store, &root)?;
            let value = match key {
                Some(key) => edit::get(&song, &keys::resolve(&ws.store, &[&root], &key)?)?.clone(),
                None => song,
            };
            let text = match &value {
                Value::String(s) => s.clone(),
                v => serde_json::to_string_pretty(v)?,
            };
            Reply::new(value, text)
        }
        Command::Set { key, value } => {
            let ws = open()?;
            let value = json::parse(value.as_bytes()).unwrap_or_else(|_| value.into());
            let key = resolve(&ws, &key)?;
            edited(ops::edit(&ws, "set", |song| edit::set(song, &key, value))?, Some(key))?
        }
        Command::Add { what } => add(&open()?, what)?,
        Command::Rm { keys } => {
            let ws = open()?;
            let keys = keys.iter().map(|k| resolve(&ws, k)).collect::<Result<Vec<_>>>()?;
            edited(ops::edit(&ws, "rm", |song| keys.iter().try_for_each(|k| edit::remove(song, k)))?, None)?
        }
        Command::Mv { key, to, start, position } => {
            let ws = open()?;
            let key = resolve(&ws, &key)?;
            let to = to.map(|t| resolve(&ws, &t)).transpose()?;
            need!(
                to.is_some() || start.is_some() || position.is_some(),
                Usage,
                "Say where, with --to, --start or --position"
            );
            let mut moved = key.clone();
            let changes = ops::edit(&ws, "mv", |song| match position {
                Some(n) => {
                    let parts = keys::split(&key);
                    need!(
                        parts.len() == 2 && parts[0] == "tracks" && n > 0,
                        Usage,
                        "--position moves a track, counted from 1"
                    );
                    edit::move_track(song, &parts[1], n - 1)
                }
                None => {
                    moved = edit::move_clip(song, &key, to.as_deref(), start)?;
                    Ok(())
                }
            })?;
            edited(changes, Some(moved))?
        }
        Command::Export { file, from, force } => export(&open()?, &file, from.as_deref(), force)?,
        Command::Remote { action } => {
            let ws = open()?;
            match action.unwrap_or(RemoteAction::List) {
                RemoteAction::Add { name, path } => remote::add(&ws.store, &name, &path)?,
                RemoteAction::Remove { name } => remote::remove(&ws.store, &name)?,
                RemoteAction::List => {}
            }
            let all = remote::remotes(&ws.store)?;
            let text = all.iter().map(|(k, v)| format!("{}  {}\n", bold(&safe(k)), safe(v))).collect::<String>();
            Reply::new(json!({ "remotes": all }), text)
        }
        Command::Fetch { remote } => {
            let value = remote::fetch(&open()?, &remote)?;
            let names: Vec<_> = json::strings(&value, "changed").map(safe).collect();
            let text = if names.is_empty() { "Nothing new".into() } else { format!("New: {}", names.join(", ")) };
            Reply::new(value, text)
        }
        Command::Pull { remote, merge, ff_only } => {
            let options = Merge { forward_only: ff_only, ..merge_options(merge)? };
            finished(remote::pull(&open()?, &remote, &options)?)?
        }
        Command::Push { remote, names, tags, force } => {
            let value = remote::push(&open()?, &remote, &remote::Push { names, tags, force })?;
            let names: Vec<_> = value["pushed"].as_object().into_iter().flatten().map(|(k, _)| safe(k)).collect();
            let mut text = match names.is_empty() {
                true => format!("{} already has everything", safe(&remote)),
                false => format!("Pushed {} to {}", names.join(", "), safe(&remote)),
            };
            for copy in json::strings(&value, "behind") {
                text += &format!("\nThere, {copy} needs mvc update")
            }
            Reply::new(value, text)
        }
        Command::Bundle { action: BundleAction::Create { file, names } } => {
            let value = remote::bundle(&open()?, &file, &names)?;
            let size = size(value["bytes"].as_u64().unwrap_or(0));
            let text = format!(
                "Wrote {} ({}, {size})",
                file.display(),
                count(value["names"].as_u64().unwrap_or(0) as usize, "name")
            );
            Reply::new(value, text)
        }
        Command::Bundle { action: BundleAction::Import { file, name } } => {
            let value = remote::import_bundle(&open()?, &file, &name)?;
            let names: Vec<_> = json::strings(&value, "versions").map(safe).collect();
            Reply::new(value, format!("Imported {}. Combine one with mvc merge.", names.join(", ")))
        }
        Command::Check { path } => check_path(path)?,
        Command::Gc { days, dry_run } => {
            let value = ops::collect(&open()?, days, dry_run)?;
            let text = format!(
                "{} {} ({})",
                if dry_run { "Would remove" } else { "Removed" },
                count(value["files"].as_u64().unwrap_or(0) as usize, "file"),
                size(value["bytes"].as_u64().unwrap_or(0))
            );
            Reply::new(value, text)
        }
        Command::Config { key, value, unset } => config(&open()?.store, key, value, unset)?,
        Command::Completions { shell } => {
            let mut out = vec![];
            clap_complete::generate(shell, &mut Cli::command(), "mvc", &mut out);
            let text = String::from_utf8(out)?;
            Reply::new(json!({ "script": text }), text.clone())
        }
        Command::Version => Reply::new(
            json!({"mvc": env!("CARGO_PKG_VERSION"), "store": store::FORMAT, "log": "vibe-version-log 1"}),
            format!("mvc {} (store {:?}, log \"vibe-version-log\" 1)", env!("CARGO_PKG_VERSION"), store::FORMAT),
        ),
        // Both are handled before the command is parsed.
        Command::Git | Command::Batch { .. } => fail!(Usage, "Start this from the command line"),
    })
}

fn several(done: Vec<Done>) -> Result<Reply> {
    let text: Vec<_> = done.iter().map(show::done).collect();
    Ok(Reply::new(json!({ "done": done }), text.join("\n")))
}
fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => count(bytes as usize, "byte"),
        1024..1_048_576 => format!("{} KiB", bytes / 1024),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
    }
}
/// A key in the song file.
fn resolve(ws: &Workspace, typed: &str) -> Result<String> {
    keys::resolve(&ws.store, &[&root_of(ws, None)?], typed)
}
fn edited(changes: Vec<Change>, key: Option<String>) -> Result<Reply> {
    let mut reply = list_changes(&changes);
    if changes.is_empty() {
        reply.text = "Nothing changed".into()
    }
    if let Some(key) = key {
        reply.value["key"] = key.into()
    }
    Ok(reply)
}

fn init(file: Option<PathBuf>, message: String) -> Result<Reply> {
    let file = match file.or_else(workspace::named_song) {
        Some(file) => file,
        None => {
            let songs: Vec<PathBuf> = std::fs::read_dir(".")?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "vibe"))
                .collect();
            match <[PathBuf; 1]>::try_from(songs) {
                Ok([file]) => file,
                Err(all) if all.is_empty() => fail!(NotFound, "No .vibe file here. Name one with mvc init SONG.vibe."),
                Err(_) => fail!(Usage, "Several songs are here. Name one with mvc init SONG.vibe."),
            }
        }
    };
    let ws = Workspace::init(&file)?;
    if ws.tip()?.is_some() {
        let version = ws.version()?;
        return Ok(Reply::new(
            json!({"file": ws.file, "store": ws.store.dir(), "version": version, "result": "unchanged"}),
            format!("{} already has a history, on {}", file.display(), safe(&version)),
        ));
    }
    let done = ops::commit(&ws, &Commit { summary: message, ..Commit::default() })?;
    let mut value = serde_json::to_value(&done)?;
    value["file"] = json!(ws.file);
    value["store"] = json!(ws.store.dir());
    Ok(Reply::new(value, format!("{}\nHistory: {}", show::done(&done), ws.store.dir().display())))
}

fn status(ws: &Workspace) -> Result<Reply> {
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let tip = refs.get(&version).cloned();
    let base = ws.base(&refs)?;
    let from = base.as_ref().map(|b| ws.store.root(b)).transpose()?;
    let missing = !ws.file.exists();
    let clean = missing || ws.is_clean()?;
    let changes = match (clean, ws.load()?) {
        (false, Some(root)) => diff::diff(&ws.store, from.as_deref(), &root)?,
        _ => vec![],
    };
    let behind = match (&tip, &base) {
        (Some(tip), Some(base)) if tip != base => history::ahead_behind(&ws.store, tip, base)?.0,
        _ => 0,
    };
    let state = ws.state();
    let operation = state.operation.as_ref().map(|o| text(o, "command").to_owned());
    let stashes = store::names(&refs, "stash/").count();
    let mut out = format!("On {}", bold(&safe(&version)));
    match &tip {
        Some(tip) => {
            let node = ws.store.checkpoint(tip)?;
            out += &format!("  {} {}\n", paint("33", short(tip)), safe(text(&node, "summary")))
        }
        None => out += ", which has no checkpoints yet\n",
    }
    if !ws.name.is_empty() {
        out += &format!("Working copy {}\n", safe(&ws.name))
    }
    if behind > 0 {
        out += &format!("{} behind {}. Run mvc update.\n", count(behind, "checkpoint"), safe(&version))
    }
    if let Some(command) = &operation {
        out += &format!("A {command} is unfinished. See mvc conflicts, then mvc continue or mvc abort.\n")
    }
    if state.bisect.is_some() {
        out += "A bisect is running. Answer with mvc bisect good or bad.\n"
    }
    if missing {
        out += &format!("{} is missing. mvc restore writes it.\n", ws.file.display())
    } else if changes.is_empty() {
        out += "No unrecorded changes\n"
    } else {
        out += &format!("{}\n{}", count(changes.len(), "unrecorded change"), show::changes(&changes, "  "))
    }
    if stashes > 0 {
        out += &format!("{}\n", count(stashes, "stash entry").replace("entrys", "entries"))
    }
    Ok(Reply::new(
        json!({
            "file": ws.file, "store": ws.store.dir(), "copy": ws.name, "version": version, "tip": tip, "base": base,
            "clean": clean, "missing": missing, "behind": behind, "operation": operation,
            "bisect": state.bisect.is_some(), "stashes": stashes, "changes": changes,
        }),
        out,
    ))
}

fn outline(ws: &Workspace, checkpoint: Option<&str>) -> Result<Reply> {
    let root = root_of(ws, checkpoint)?;
    let value = edit::outline(ws, &root)?;
    let mut out = format!(
        "{}  {}, {} BPM, {}\n",
        bold(&safe(text(&value, "name"))),
        safe(text(&value, "key")),
        plain(number(&value, "bpm")),
        count(value["recordings"].as_u64().unwrap_or(0) as usize, "recording")
    );
    for t in json::list(&value, "tracks") {
        let kind = if t["bus"] == true { "bus" } else { text(t, "sound") };
        out += &format!("{}  {}  {}\n", dim(text(t, "id")), bold(&safe(text(t, "name"))), kind);
        for c in json::list(t, "clips") {
            let start = number(c, "start");
            let what = match c.get("notes") {
                Some(n) => count(n.as_u64().unwrap_or(0) as usize, "note"),
                None => "recording".into(),
            };
            out += &format!(
                "  {}  {}  beats {} to {}, {what}{}\n",
                dim(text(c, "id")),
                safe(text(c, "name")),
                plain(start),
                plain(start + number(c, "length")),
                if c["muted"] == true { ", muted" } else { "" }
            )
        }
        let lanes: Vec<_> = json::strings(t, "automation").map(safe).collect();
        if !lanes.is_empty() {
            out += &format!("  automation: {}\n", lanes.join(", "))
        }
    }
    for c in json::list(&value, "cues") {
        let kind = if c["lyric"] == true { "lyric" } else { "marker" };
        out += &format!(
            "{}  {kind} at beat {}: {}\n",
            dim(text(c, "id")),
            plain(number(c, "start")),
            safe(text(c, "text"))
        )
    }
    Ok(Reply::new(value, out))
}

fn compare(ws: &Workspace, names: &[String], only: &[String]) -> Result<Vec<Change>> {
    let (from, to) = match names {
        [] => {
            let refs = ws.store.refs()?;
            (ws.base(&refs)?.map(|b| ws.store.root(&b)).transpose()?, root_of(ws, None)?)
        }
        [one] => {
            if let Some((a, b)) = one.split_once("...") {
                let name = |n: &str| ws.find_checkpoint(if n.is_empty() { "HEAD" } else { n });
                let (a, b) = (name(a)?, name(b)?);
                (ops::merge_base(&ws.store, &a, &b)?, ws.store.root(&b)?)
            } else if let Some((a, b)) = one.split_once("..") {
                let name = |n: &str| root_of(ws, Some(if n.is_empty() { "HEAD" } else { n }));
                (Some(name(a)?), name(b)?)
            } else {
                (Some(root_of(ws, Some(one))?), root_of(ws, None)?)
            }
        }
        [a, b, ..] => (Some(root_of(ws, Some(a))?), root_of(ws, Some(b))?),
    };
    let mut roots = vec![to.as_str()];
    roots.extend(from.as_deref());
    let only = ops::resolve_keys(ws, &roots, only)?;
    let mut changes = diff::diff(&ws.store, from.as_deref(), &to)?;
    if !only.is_empty() {
        changes.retain(|c| only.iter().any(|k| covers(k, &c.key)))
    }
    Ok(changes)
}

struct Filter {
    only: Vec<String>,
    grep: Option<String>,
    by: Option<String>,
    since: Option<String>,
    until: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn history_list(
    ws: &Workspace,
    typed: &[String],
    limit: Option<usize>,
    all: bool,
    graph: bool,
    first_parent: bool,
    filter: Filter,
    with_changes: bool,
) -> Result<Reply> {
    let refs = ws.store.refs()?;
    let (mut tips, mut without) = (vec![], vec![]);
    for name in typed {
        match name.split_once("..") {
            Some((a, b)) => {
                without.push(ws.find_checkpoint(if a.is_empty() { "HEAD" } else { a })?);
                tips.push(ws.find_checkpoint(if b.is_empty() { "HEAD" } else { b })?)
            }
            None => tips.push(ws.find_checkpoint(name)?),
        }
    }
    if all {
        tips.extend(store::versions(&refs).chain(store::names(&refs, "tag/")).map(|(_, v)| v.to_owned()))
    } else if tips.is_empty()
        && let Some(tip) = refs.get(&ws.version_in(&refs)?)
    {
        tips.push(tip.clone())
    }
    let mut roots = tips.iter().map(|t| ws.store.root(t)).collect::<Result<Vec<_>>>()?;
    roots.extend(ws.tip()?.map(|t| ws.store.root(&t)).transpose()?);
    let only = ops::resolve_keys(ws, &roots.iter().map(String::as_str).collect::<Vec<_>>(), &filter.only)?;
    let plain_list = without.is_empty() && !first_parent && !graph;
    let filtered = !only.is_empty()
        || filter.grep.is_some()
        || filter.by.is_some()
        || filter.since.is_some()
        || filter.until.is_some();
    let nodes = match limit {
        Some(n) if plain_list && !filtered => history::newest(&ws.store, tips.iter().map(String::as_str), n)?,
        _ => history::list(&ws.store, tips.iter().map(String::as_str), &without, first_parent)?,
    };
    let mut kept = vec![];
    for (hash, node) in nodes {
        if limit.is_some_and(|n| kept.len() >= n) {
            break;
        }
        let time = text(&node, "time");
        let mentions = |text: &str, part: &str| text.to_lowercase().contains(&part.to_lowercase());
        let author = &node["author"];
        let keep = filter.since.as_deref().is_none_or(|t| time >= t)
            && filter.until.as_deref().is_none_or(|t| time < t)
            && filter.grep.as_deref().is_none_or(|g| mentions(text(&node, "summary"), g))
            && filter.by.as_deref().is_none_or(|b| {
                ["kind", "name", "title", "model", "thread"].iter().any(|n| mentions(text(author, n), b))
            });
        if !keep {
            continue;
        }
        let changes = if with_changes || !only.is_empty() { history::changes(&ws.store, &node)? } else { vec![] };
        if !only.is_empty() && !changes.iter().any(|c| only.iter().any(|k| covers(k, &c.key) || covers(&c.key, k))) {
            continue;
        }
        kept.push(((hash, node), changes))
    }
    let labels = history::labels(&refs);
    let rows: Vec<Value> = kept
        .iter()
        .map(|((hash, node), changes)| {
            let mut row = checkpoint_value(hash, node, &labels);
            if with_changes {
                row["changes"] = json!(changes)
            }
            row
        })
        .collect();
    let line = |hash: &str, node: &Value| show::line(hash, node, &labels);
    let out = if graph {
        let nodes: Vec<_> = kept.iter().map(|(n, _)| n.clone()).collect();
        show::graph(&nodes, |(hash, node)| line(hash, node))
    } else {
        kept.iter()
            .map(|((hash, node), changes)| {
                let more = if with_changes { show::changes(changes, "    ") } else { String::new() };
                format!("{}\n{more}", line(hash, node))
            })
            .collect()
    };
    Ok(Reply::new(json!({ "checkpoints": rows }), out))
}

fn checkpoint_value(hash: &str, node: &Value, labels: &std::collections::HashMap<&str, Vec<String>>) -> Value {
    json!({
        "id": hash, "parents": node["parents"], "root": node["root"], "time": node["time"], "author": node["author"],
        "summary": node["summary"], "names": labels.get(hash).cloned().unwrap_or_default(),
    })
}

/// List a portable log, which may come from other software.
fn log_file(file: &Path) -> Result<Reply> {
    let value = json::parse(&std::fs::read(file).with_context(|| format!("Could not read {}", file.display()))?)?;
    log::check(&value)?;
    let mut rows: Vec<&Value> = json::list(&value, "checkpoints").iter().collect();
    rows.sort_by(|a, b| (text(b, "time"), text(b, "id")).cmp(&(text(a, "time"), text(a, "id"))));
    let mut labels: std::collections::HashMap<&str, Vec<String>> = Default::default();
    for (kind, prefix) in [("branches", ""), ("tags", "tag: ")] {
        for (name, hash) in value[kind].as_object().into_iter().flatten() {
            labels.entry(hash.as_str().unwrap_or_default()).or_default().push(format!("{prefix}{name}"))
        }
    }
    let out = rows
        .iter()
        .map(|row| {
            // A log has no summaries, so describe the changes it lists.
            let mut parts = vec![];
            for op in ["added", "removed", "modified"] {
                let n = json::list(row, "tracks").iter().filter(|t| text(t, "op") == op).count();
                if n > 0 {
                    parts.push(format!("{} {op}", count(n, "track")))
                }
            }
            let fields: Vec<_> = json::strings(row, "song_keys").filter(|k| *k != "tracks").collect();
            if fields.len() > 3 {
                parts.push("song settings".into())
            } else {
                parts.extend(fields.into_iter().map(String::from))
            }
            let summary = if parts.is_empty() { "No changes".into() } else { parts.join(", ") };
            let node = json!({"time": row["time"], "summary": summary, "author": {"kind": row["author"]}});
            show::line(text(row, "id"), &node, &labels) + "\n"
        })
        .collect::<String>();
    Ok(Reply::new(value, out))
}

fn show_checkpoint(ws: &Workspace, typed: &str, full: bool) -> Result<Reply> {
    let hash = ws.find_checkpoint(typed)?;
    let node = ws.store.checkpoint(&hash)?;
    let refs = ws.store.refs()?;
    let labels = history::labels(&refs);
    let mut value = checkpoint_value(&hash, &node, &labels);
    value["root"] = node["root"].clone();
    if full {
        value["song"] = song::nested(&ws.store, text(&node, "root"))?;
        let text = serde_json::to_string_pretty(&value)?;
        return Ok(Reply::new(value, text));
    }
    let changes = history::changes(&ws.store, &node)?;
    let mut out = format!(
        "{} {}{}\n",
        dim("checkpoint"),
        paint("33", &hash),
        labels.get(hash.as_str()).map(|l| format!("  ({})", safe(&l.join(", ")))).unwrap_or_default()
    );
    let parents: Vec<_> = history::parents(&node).map(short).collect();
    if !parents.is_empty() {
        out += &format!("{}    {}\n", dim("parents"), parents.join(" "))
    }
    let author = &node["author"];
    let model = text(author, "model");
    let model = if model.is_empty() { String::new() } else { format!(" ({})", safe(model)) };
    out += &format!("{}     {}{model}\n", dim("author"), safe(&author_name(author)));
    out += &format!("{}       {}\n\n    {}\n\n", dim("time"), text(&node, "time"), bold(&safe(text(&node, "summary"))));
    out += &show::changes(&changes, "");
    value["changes"] = json!(changes);
    Ok(Reply::new(value, out))
}

fn branches(ws: &Workspace, deleted: bool) -> Result<Reply> {
    let refs = ws.store.refs()?;
    if deleted {
        let mut rows = vec![];
        let mut out = String::new();
        for (key, hash) in store::names(&refs, "deleted/") {
            let mut parts = key.splitn(3, '/');
            let (time, name) =
                (parts.next().and_then(|t| t.parse::<i64>().ok()).unwrap_or(0), parts.nth(1).unwrap_or_default());
            let date =
                time::OffsetDateTime::from_unix_timestamp(time).map(|t| t.date().to_string()).unwrap_or_default();
            out += &format!("{}  {}  deleted {date}\n", bold(&safe(name)), paint("33", short(hash)));
            rows.push(json!({"name": name, "id": hash, "deleted": time}))
        }
        return Ok(Reply::new(json!({ "deleted": rows }), out));
    }
    let here = ws.version_in(&refs)?;
    let used: Vec<(String, String)> = ws
        .copies()?
        .iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| Ok((c.version()?, c.name.clone())))
        .collect::<Result<_>>()?;
    let main = refs.get("Main").or_else(|| refs.get(&here));
    let mut out = String::new();
    let mut rows = vec![];
    for (name, hash) in store::versions(&refs) {
        let node = ws.store.checkpoint(hash)?;
        let (ahead, behind) = match main {
            Some(main) => history::ahead_behind(&ws.store, hash, main)?,
            None => (0, 0),
        };
        let copy = used.iter().find(|(v, _)| v == name).map(|(_, c)| c);
        let mark = if name == here { paint("32", "*") } else { " ".into() };
        let mut notes = vec![];
        if ahead > 0 {
            notes.push(format!("{ahead} ahead"))
        }
        if behind > 0 {
            notes.push(format!("{behind} behind"))
        }
        notes.extend(copy.map(|c| format!("in {}", safe(c))));
        let notes = if notes.is_empty() { String::new() } else { format!("  {}", dim(&notes.join(", "))) };
        out += &format!(
            "{mark} {}  {}  {}{notes}\n",
            bold(&safe(name)),
            paint("33", short(hash)),
            safe(text(&node, "summary"))
        );
        rows.push(json!({
            "name": name, "id": hash, "current": name == here, "ahead": ahead, "behind": behind, "copy": copy,
            "summary": node["summary"], "time": node["time"],
        }))
    }
    Ok(Reply::new(json!({ "versions": rows }), out))
}

fn conflicts(value: Value) -> Result<Reply> {
    let mut out = format!(
        "A {} of {} into {}\n",
        text(&value, "command"),
        safe(text(&value, "theirs")),
        safe(text(&value, "version"))
    );
    let open = json::list(&value, "conflicts");
    for c in open {
        let find = |name: &str| c[name].clone();
        out += &show::conflict(&crate::merge::Conflict {
            key: text(c, "key").into(),
            reason: match text(c, "reason") {
                "removed" => crate::merge::Reason::Removed,
                "overlap" => crate::merge::Reason::Overlap,
                _ => crate::merge::Reason::Value,
            },
            label: text(c, "label").into(),
            base: find("base"),
            ours: find("ours"),
            theirs: find("theirs"),
            choices: vec![],
        });
        let choices: Vec<_> = json::strings(c, "choices").collect();
        out += &format!("    {}\n", dim(&format!("choices: {}", choices.join(", "))))
    }
    if let Some(problem) = value["problem"].as_str() {
        out += &format!("The combined song breaks a rule: {}\n", safe(problem))
    }
    if open.is_empty() && value["problem"].is_null() {
        out += "Everything is settled. Run mvc continue."
    }
    Ok(Reply::new(value, out))
}

fn stash(ws: &Workspace, action: Option<StashAction>) -> Result<Reply> {
    Ok(match action.unwrap_or(StashAction::Push { message: String::new(), only: vec![] }) {
        StashAction::Push { message, only } => finished(ops::stash_push(ws, &message, &only)?)?,
        StashAction::List => {
            let refs = ws.store.refs()?;
            let mut rows = vec![];
            for (name, hash) in store::names(&refs, "stash/") {
                let node = ws.store.checkpoint(hash)?;
                rows.push((name.parse::<u64>().unwrap_or(0), hash.to_owned(), node))
            }
            rows.sort_by_key(|r| std::cmp::Reverse(r.0));
            let out = rows
                .iter()
                .map(|(n, _, node)| {
                    format!(
                        "{}  {}  {}\n",
                        bold(&n.to_string()),
                        dim(&when(text(node, "time"))),
                        safe(text(node, "summary"))
                    )
                })
                .collect::<String>();
            let value: Vec<_> = rows
                .iter()
                .map(|(n, hash, node)| json!({"number": n, "id": hash, "summary": node["summary"], "time": node["time"]}))
                .collect();
            Reply::new(json!({ "stashes": value }), out)
        }
        StashAction::Show { name } => {
            let refs = ws.store.refs()?;
            let last = store::names(&refs, "stash/").filter_map(|(k, _)| k.parse::<u64>().ok()).max();
            let Some(name) = name.or(last.map(|n| n.to_string())) else { fail!(NotFound, "There is no stash") };
            let Some(hash) = refs.get(&format!("stash/{name}")) else { fail!(NotFound, "No stash {name}") };
            list_changes(&history::changes(&ws.store, &*ws.store.checkpoint(hash)?)?)
        }
        StashAction::Pop { name, prefer } => finished(ops::stash_apply(ws, name.as_deref(), true, side(prefer))?)?,
        StashAction::Apply { name, prefer } => finished(ops::stash_apply(ws, name.as_deref(), false, side(prefer))?)?,
        StashAction::Drop { name } => finished(ops::stash_drop(ws, name.as_deref())?)?,
    })
}

fn run_bisect(ws: &Workspace, action: BisectAction) -> Result<Reply> {
    let value = match action {
        BisectAction::Start { bad, good } => bisect::start(ws, &bad, &good)?,
        BisectAction::Good { checkpoint } => bisect::mark(ws, "good", checkpoint.as_deref())?,
        BisectAction::Bad { checkpoint } => bisect::mark(ws, "bad", checkpoint.as_deref())?,
        BisectAction::Skip { checkpoint } => bisect::mark(ws, "skip", checkpoint.as_deref())?,
        BisectAction::Run { command } => bisect::run(ws, &command)?,
        BisectAction::Reset => {
            bisect::reset(ws)?;
            return Ok(Reply::new(json!({"result": "reset"}), "The song is back to its version"));
        }
    };
    let line = show::line(text(&value, "id"), &value, &Default::default());
    let out = match text(&value, "result") {
        "found" if value["certain"] == true => {
            format!("The first bad checkpoint is\n{line}\nmvc bisect reset puts the song back.")
        }
        "found" => format!("Skipped checkpoints hide the exact answer. The last known bad one is\n{line}"),
        _ => format!(
            "Listen to this one, then run mvc bisect good or bad. {} left, about {}.\n{line}",
            value["left"],
            count(value["steps"].as_u64().unwrap_or(0) as usize, "step")
        ),
    };
    Ok(Reply::new(value, out))
}

fn work(action: WorkAction) -> Result<Reply> {
    let ws = open()?;
    Ok(match action {
        WorkAction::Add { name, file, branch, from } => {
            let main = ws.copies()?.remove(0);
            let file = file.unwrap_or_else(|| {
                let stem = main.file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                main.file.with_file_name(format!("{stem}.{name}.vibe"))
            });
            let version = branch.unwrap_or_else(|| name.clone());
            if !ws.store.refs()?.contains_key(&version) {
                ops::create_name(&ws, &version, &from, false, false)?;
            } else if ws.version()? == version || ws.user_of(&version)?.is_some() {
                fail!(Refused, "{version:?} is already checked out. Give each copy its own version.")
            }
            let copy = ws.add(&name, &file, &version)?;
            Reply::new(
                json!({"name": name, "file": copy.file, "version": version, "tip": copy.tip()?}),
                format!("{} is on {}. Use it with --song.", copy.file.display(), safe(&version)),
            )
        }
        WorkAction::List => {
            let mut rows = vec![];
            let mut out = String::new();
            for copy in ws.copies()? {
                let version = copy.version()?;
                let missing = !copy.present();
                let state = match missing {
                    true => "missing",
                    false if copy.is_clean()? => "clean",
                    false => "changed",
                };
                let unfinished = copy.state().operation.is_some();
                let name = if copy.name.is_empty() { "(main)" } else { &copy.name };
                out += &format!(
                    "{}  {}  {}  {state}{}\n",
                    bold(&safe(name)),
                    safe(&version),
                    copy.file.display(),
                    if unfinished { ", unfinished merge" } else { "" }
                );
                rows.push(json!({
                    "name": copy.name, "file": copy.file, "version": version, "tip": copy.tip()?, "state": state,
                    "unfinished": unfinished,
                }))
            }
            Reply::new(json!({ "copies": rows }), out)
        }
        WorkAction::Remove { name, delete_branch, force } => {
            let copies = ws.copies()?;
            let Some(copy) = copies.into_iter().find(|c| c.name == name && !name.is_empty()) else {
                fail!(NotFound, "No working copy {name:?}")
            };
            need!(
                force || !copy.present() || copy.is_clean()? && copy.state().operation.is_none(),
                Unsaved,
                "{} has unrecorded changes. Commit them, or use --force.",
                copy.file.display()
            );
            let version = copy.version()?;
            let main = Workspace::find(Some(ws.copies()?.remove(0).file))?;
            copy.remove(true)?;
            if delete_branch {
                ops::delete_version(&main, &version, force)?;
            }
            Reply::new(
                json!({"name": name, "version": version, "deleted": delete_branch}),
                format!("Removed {}", safe(&name)),
            )
        }
    })
}

fn pr(ws: &Workspace, action: PrAction) -> Result<Reply> {
    let shown = |r: request::Request| -> Result<Reply> {
        let text = format!("Request {} is {}: {}", r.number, r.state, safe(&r.title));
        Ok(Reply::new(serde_json::to_value(r)?, text))
    };
    Ok(match action {
        PrAction::Create { title, body, from, into } => {
            shown(request::create(ws, from.as_deref(), &into, &title, &body)?)?
        }
        PrAction::List { state } => {
            let all = request::all(ws, Some(state.as_str()).filter(|s| *s != "all"))?;
            let out = all
                .iter()
                .map(|r| {
                    let approved = r.reviews.values().filter(|v| *v == "approved").count();
                    let votes = if approved > 0 { format!("  {approved} approved") } else { String::new() };
                    format!(
                        "{}  {}  {} into {}  {}{votes}\n",
                        bold(&r.number.to_string()),
                        safe(&r.title),
                        safe(&r.from),
                        safe(&r.into),
                        r.state
                    )
                })
                .collect::<String>();
            Reply::new(json!({ "requests": all }), out)
        }
        PrAction::Show { number } => {
            let r = request::read(ws, &ws.store.refs()?, number)?;
            let (conflicts, problem) = if r.state == "open" { request::check(ws, &r)? } else { (vec![], None) };
            let changes = request::changes(ws, &r)?;
            let mut out = format!(
                "{} {}\n{} into {}, {}\n",
                dim(&format!("Request {number}")),
                bold(&safe(&r.title)),
                safe(&r.from),
                safe(&r.into),
                r.state
            );
            if !r.body.is_empty() {
                out += &format!("\n{}\n", r.body.lines().map(safe).collect::<Vec<_>>().join("\n"))
            }
            out += &format!("\n{}\n{}", count(changes.len(), "change"), show::stat(&changes).trim_end());
            for e in r.events.iter().skip(1) {
                let what = match (text(e, "event"), text(e, "verdict")) {
                    ("reviewed", "approved") => "approved".into(),
                    ("reviewed", _) => "asked for changes".into(),
                    (event, _) => event.to_owned(),
                };
                let on =
                    if text(e, "label").is_empty() { String::new() } else { format!(" on {}", safe(text(e, "label"))) };
                let body =
                    if text(e, "body").is_empty() { String::new() } else { format!(": {}", safe(text(e, "body"))) };
                out += &format!(
                    "\n{}  {} {what}{on}{body}",
                    dim(&when(text(e, "time"))),
                    bold(&safe(&author_name(&e["author"])))
                )
            }
            if r.state == "open" {
                out += &match (&conflicts[..], &problem) {
                    ([], None) => "\n\nIt can be merged.".to_owned(),
                    ([], Some(p)) => format!("\n\nMerging would break a rule: {}", safe(p)),
                    (c, _) => format!(
                        "\n\n{}\n{}",
                        count(c.len(), "conflict"),
                        c.iter().map(show::conflict).collect::<String>()
                    ),
                };
            }
            let mut value = serde_json::to_value(&r)?;
            value["changes"] = json!(changes);
            value["conflicts"] = json!(conflicts);
            value["problem"] = json!(problem);
            Reply::new(value, out)
        }
        PrAction::Diff { number } => {
            let r = request::read(ws, &ws.store.refs()?, number)?;
            list_changes(&request::changes(ws, &r)?)
        }
        PrAction::Checkout { number } => {
            let r = request::read(ws, &ws.store.refs()?, number)?;
            finished(ops::switch(ws, &r.from, None, Dirty::Refuse)?)?
        }
        PrAction::Comment { number, body, on } => {
            let mut what = json!({"event": "commented", "body": body});
            if let Some(on) = on {
                let r = request::read(ws, &ws.store.refs()?, number)?;
                let key = request::place(ws, &r, &on)?;
                // Keep the words too, because the item may be deleted later.
                let change = request::changes(ws, &r)?.into_iter().find(|c| c.key == key);
                what["label"] = change.map_or(on, |c| c.label).into();
                what["key"] = key.into();
            }
            shown(request::act(ws, number, what)?)?
        }
        PrAction::Review { number, approve, request_changes, body } => {
            let verdict = match (approve, request_changes) {
                (true, _) => "approved",
                (_, true) => "changes",
                _ => fail!(Usage, "Use --approve or --request-changes. mvc pr comment does neither."),
            };
            shown(request::act(ws, number, json!({"event": "reviewed", "verdict": verdict, "body": body}))?)?
        }
        PrAction::Edit { number, title, body, into } => {
            need!(title.is_some() || body.is_some() || into.is_some(), Usage, "Give a new --title, --body or --into");
            let mut what = json!({"event": "edited"});
            if let Some(into) = &into {
                need!(ws.store.refs()?.contains_key(into), NotFound, "No version {into:?}");
            }
            for (name, value) in [("title", title), ("body", body), ("into", into)] {
                if let Some(value) = value {
                    what[name] = value.into()
                }
            }
            shown(request::act(ws, number, what)?)?
        }
        PrAction::Merge { number, merge, delete_branch, force } => {
            let options = merge_options(merge)?;
            let dry_run = options.dry_run;
            let r = request::read(ws, &ws.store.refs()?, number)?;
            let here = ws.version()? == r.into;
            let options = request::MergeRequest { merge: options, delete_version: delete_branch, force };
            let done = request::merge(ws, number, &options)?;
            if here && !dry_run { finished(done)? } else { tried(done, dry_run)? }
        }
        PrAction::Close { number } => shown(request::act(ws, number, json!({"event": "closed"}))?)?,
        PrAction::Reopen { number } => shown(request::act(ws, number, json!({"event": "reopened"}))?)?,
    })
}

fn add(ws: &Workspace, what: AddWhat) -> Result<Reply> {
    let key = |typed: &str| resolve(ws, typed);
    let mut made = String::new();
    let changes = match what {
        AddWhat::Track { name, sound, bus } => ops::edit(ws, "add track", |song| {
            made = edit::add_track(song, &name, &sound, bus)?;
            Ok(())
        })?,
        AddWhat::Clip { track, name, start, length, notes } => {
            let track = key(&track)?;
            let notes = notes.iter().map(|n| edit::parse_note(n)).collect::<Result<Vec<_>>>()?;
            let end =
                notes.iter().map(|n| n[1].as_f64().unwrap_or(0.) + n[2].as_f64().unwrap_or(0.)).fold(0., f64::max);
            let length = length.unwrap_or_else(|| ((end / 4.).ceil() * 4.).max(4.));
            ops::edit(ws, "add clip", |song| {
                made = edit::add_clip(song, &track, edit::NewClip { name: &name, start, length, notes, sample: None })?;
                Ok(())
            })?
        }
        AddWhat::Note { clip, notes } => {
            let clip = key(&clip)?;
            let notes = notes.iter().map(|n| edit::parse_note(n)).collect::<Result<Vec<_>>>()?;
            made = clip.clone();
            ops::edit(ws, "add note", |song| edit::add_notes(song, &clip, notes))?
        }
        AddWhat::Point { track, target, beat, value, curve } => {
            let track = key(&track)?;
            ops::edit(ws, "add point", |song| {
                made = edit::add_point(song, &track, &target, beat, value, curve.as_deref())?;
                Ok(())
            })?
        }
        AddWhat::Marker { text, beat } => ops::edit(ws, "add marker", |song| {
            made = edit::add_cue(song, &text, beat, false)?;
            Ok(())
        })?,
        AddWhat::Lyric { text, beat } => ops::edit(ws, "add lyric", |song| {
            made = edit::add_cue(song, &text, beat, true)?;
            Ok(())
        })?,
        AddWhat::Audio { file, track, start, length } => {
            let track = track.map(|t| key(&t)).transpose()?;
            ops::edit(ws, "add audio", |song| {
                made = edit::add_audio(&ws.store, song, &file, track.as_deref(), start, length)?;
                Ok(())
            })?
        }
    };
    let mut reply = edited(changes, Some(made.clone()))?;
    reply.text += &dim(&made);
    Ok(reply)
}

fn export(ws: &Workspace, file: &Path, from: Option<&str>, force: bool) -> Result<Reply> {
    need!(force || !file.exists(), Refused, "{} already exists. Use --force to replace it.", file.display());
    need!(std::path::absolute(file)? != ws.file, Usage, "That is the song itself. Use mvc restore to change it.");
    let root = root_of(ws, from)?;
    let extension = file.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    let data = match extension.as_str() {
        "vibe" => song::export(&ws.store, &root)?,
        "mid" | "midi" => midi::export(&song::nested(&ws.store, &root)?),
        "json" => serde_json::to_vec_pretty(&song::nested(&ws.store, &root)?)?,
        _ => fail!(Usage, "Export to a .vibe, .mid or .json file"),
    };
    std::fs::write(file, &data).with_context(|| format!("Could not write {}", file.display()))?;
    Ok(Reply::new(json!({"file": file, "bytes": data.len()}), format!("Wrote {}", file.display())))
}

fn check_path(path: Option<PathBuf>) -> Result<Reply> {
    let path = match path {
        Some(path) if path.extension().is_some_and(|e| e == "vibe") => {
            Workspace::find(Some(path))?.store.dir().to_owned()
        }
        Some(path) => path,
        None => open()?.store.dir().to_owned(),
    };
    match check::check(&path) {
        Ok(mut value) => {
            let kind = text(&value, "kind").to_owned();
            let counts: Vec<String> =
                ["checkpoints", "versions", "tags", "objects", "recordings", "noncanonical_objects"]
                    .iter()
                    .filter_map(|name| {
                        let n = value.get(*name)?.as_u64().filter(|n| *n > 0)? as usize;
                        Some(count(n, &name.trim_end_matches('s').replace('_', " ")))
                    })
                    .collect();
            let counts = if counts.is_empty() { "empty".into() } else { counts.join(", ") };
            value["valid"] = true.into();
            Ok(Reply::new(value, format!("valid {kind}: {counts}")))
        }
        Err(e) => {
            // The answer is that it is invalid, so report that as the result.
            if crate::error::failure(&e).is_some_and(|f| f.kind == crate::error::Kind::NotFound) && !path.exists() {
                return Err(e);
            }
            let message = format!("{e:#}");
            Ok(Reply { value: json!({"valid": false, "error": message}), text: format!("invalid: {message}"), code: 1 })
        }
    }
}

fn config(store: &Store, key: Option<String>, value: Option<String>, unset: bool) -> Result<Reply> {
    const KNOWN: [&str; 2] = ["author.name", "require_approvals"];
    let mut all = ops::config(store)?;
    let Some(key) = key else {
        let text = KNOWN.iter().filter_map(|k| Some(format!("{k}  {}\n", all.get(*k)?))).collect::<String>();
        return Ok(Reply::new(all, text));
    };
    need!(KNOWN.contains(&key.as_str()), Usage, "Unknown setting {key:?}. There is {}.", KNOWN.join(" and "));
    if unset {
        all.as_object_mut().unwrap().remove(&key);
        store::write_side(store, "config.json", &all)?;
    } else if let Some(value) = value {
        all[&key] = match key.as_str() {
            "require_approvals" => value.parse::<u64>().ok().with_context(|| "Give a number of approvals")?.into(),
            _ => value.into(),
        };
        store::write_side(store, "config.json", &all)?;
    }
    let value = all.get(&key).cloned().unwrap_or(Value::Null);
    let text = value.as_str().map_or_else(|| if value.is_null() { String::new() } else { value.to_string() }, safe);
    Ok(Reply::new(json!({ key: value }), text))
}
