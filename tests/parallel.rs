//! Several people and agents in one history: working copies, requests, sharing and races.
mod common;
use common::*;
use serde_json::json;
use std::{fs, path::PathBuf};

fn copy(s: &Song, name: &str) -> PathBuf {
    s.ok(&["work", "add", name])["file"].as_str().unwrap().into()
}

#[test]
fn working_copies_are_separate() {
    let s = Song::new();
    let (keys, bass) = (copy(&s, "keys"), copy(&s, "bass"));
    // Without a name, the folder means the song itself.
    assert_eq!(s.ok_in(s.folder.path(), &["status"])["copy"], "");
    s.fails(&["switch", "keys"], "refused");
    s.ok_in(&keys, &["set", "Keys/pan", "0.5"]);
    s.ok_in(&keys, &["commit", "-m", "Pan"]);
    s.ok_in(&bass, &["set", "Bass/pan", "-0.5"]);
    s.ok_in(&bass, &["commit", "-m", "Bass"]);
    assert_eq!((s.get("Keys/pan"), s.ok(&["status"])["clean"].clone()), (json!(0.0), json!(true)));
    assert_eq!(s.ok(&["work", "list"])["copies"].as_array().unwrap().len(), 3);
    s.ok(&["merge", "keys", "bass"]);
    assert_eq!((s.get("Keys/pan"), s.get("Bass/pan")), (json!(0.5), json!(-0.5)));
    s.ok_in(&bass, &["set", "bpm", "90"]);
    s.fails(&["work", "remove", "bass"], "unsaved");
    s.ok(&["work", "remove", "bass", "--force"]);
    s.ok(&["work", "remove", "keys", "--delete-branch"]);
    assert!(!keys.exists() && !bass.exists());
    s.fails(&["show", "keys"], "not_found");
    s.ok(&["show", "bass"]);
    s.check();
}

#[test]
fn copies_of_one_version_catch_up() {
    let s = Song::new();
    let other = copy(&s, "other");
    s.ok_in(&other, &["set", "bpm", "120"]);
    s.ok_in(&other, &["commit", "-m", "Tempo"]);
    s.ok(&["branch", "Side"]);
    s.ok(&["switch", "Side"]);
    s.set("Keys/pan", "0.5");
    s.commit("Pan");
    // A copy without changes of its own follows its version.
    s.ok(&["merge", "Side", "--into", "other"]);
    assert_eq!((s.ok_get(&other, "Keys/pan"), s.ok_get(&other, "bpm")), (json!(0.5), json!(120.0)));
    // One with changes waits until it is asked to update.
    s.ok_in(&other, &["set", "Bass/pan", "0.2"]);
    s.set("Keys/pan", "0.7");
    s.commit("More pan");
    let done = s.ok(&["merge", "Side", "--into", "other"]);
    assert_eq!(done["behind"].as_array().unwrap().len(), 1);
    assert_eq!((s.ok_get(&other, "Keys/pan"), &s.ok_in(&other, &["status"])["behind"]), (json!(0.5), &json!(2)));
    s.fails_in(&other, &["commit", "-m", "Late"], "stale");
    s.ok_in(&other, &["update"]);
    assert_eq!((s.ok_get(&other, "Keys/pan"), s.ok_get(&other, "Bass/pan")), (json!(0.7), json!(0.2)));
    s.ok_in(&other, &["commit", "-m", "Late"]);
    assert_eq!(s.ok_in(&other, &["status"])["clean"], true);
    s.check();
}

#[test]
fn a_request_from_start_to_merge() {
    let s = Song::new();
    let hook = copy(&s, "hook");
    s.ok_in(&hook, &["set", "Keys/Hook/notes/72@0/velocity", "0.5"]);
    s.ok_in(&hook, &["--agent", "Writer", "commit", "-m", "Softer hook"]);
    let made = s.ok_in(&hook, &["--agent", "Writer", "pr", "create", "-b", "It was too loud."]);
    assert_eq!((&made["number"], &made["title"]), (&json!(1), &json!("Softer hook")));
    s.fails_in(&hook, &["pr", "create"], "refused");
    s.ok(&["config", "require_approvals", "1"]);
    s.ok(&["pr", "comment", "1", "-b", "Even softer?", "--on", "Keys/Hook"]);
    s.ok(&["--agent", "Critic", "pr", "review", "1", "--request-changes", "-b", "Yes"]);
    s.fails(&["pr", "merge", "1"], "refused");
    s.ok_in(&hook, &["set", "Keys/Hook/notes/72@0/velocity", "0.3"]);
    s.ok_in(&hook, &["commit", "-m", "Softer still"]);
    assert_eq!(s.ok(&["pr", "show", "1"])["outdated"], true);
    s.ok(&["--agent", "Critic", "pr", "review", "1", "--approve"]);
    let shown = s.ok(&["pr", "show", "1"]);
    assert_eq!((&shown["reviews"], &shown["outdated"]), (&json!({"Critic": "approved"}), &json!(false)));
    assert_eq!((shown["events"].as_array().unwrap().len(), Song::labels(&shown).len()), (4, 1));
    s.ok(&["pr", "merge", "1"]);
    assert_eq!(s.ok(&["show"])["summary"], "Softer hook (request 1)");
    assert_eq!(s.get("Keys/Hook/notes/72@0/velocity"), 0.3);
    assert_eq!(s.ok(&["pr", "show", "1"])["state"], "merged");
    s.fails(&["pr", "merge", "1"], "refused");
    assert_eq!(s.ok(&["pr", "list"])["requests"], json!([]));
    // The merge and the request are one change.
    s.ok(&["undo"]);
    assert_eq!(
        (s.ok(&["show"])["summary"].clone(), s.ok(&["pr", "show", "1"])["state"].clone()),
        (json!("Start"), json!("open"))
    );
    // The version is in use, so this fails before it merges anything.
    s.fails(&["pr", "merge", "1", "--delete-branch"], "refused");
    assert_eq!(s.ok(&["pr", "show", "1"])["state"], "open");
    s.ok(&["work", "remove", "hook"]);
    s.ok(&["pr", "merge", "1", "--delete-branch"]);
    s.check();
}

#[test]
fn a_request_with_a_conflict() {
    let s = Song::new();
    s.ok(&["switch", "-c", "Slow"]);
    s.set("bpm", "80");
    s.commit("Slow");
    s.ok(&["pr", "create"]);
    s.ok(&["switch", "Main"]);
    s.set("bpm", "120");
    s.commit("Fast");
    assert_eq!(s.ok(&["pr", "show", "1"])["conflicts"][0]["label"], "tempo");
    assert_eq!(s.run(&["pr", "merge", "1"]).code, 3);
    s.ok(&["resolve", "bpm", "--value", "100"]);
    s.ok(&["continue"]);
    assert_eq!(s.ok(&["pr", "show", "1"])["state"], "merged");
}

#[test]
fn eight_agents_at_once() {
    let s = Song::new();
    let names: Vec<String> = (0..8).map(|i| format!("agent{i}")).collect();
    let copies: Vec<PathBuf> = names.iter().map(|n| copy(&s, n)).collect();
    std::thread::scope(|scope| {
        for (i, file) in copies.iter().enumerate() {
            let s = &s;
            scope.spawn(move || {
                let track = format!("Part {i}");
                s.ok_in(file, &["add", "track", &track]);
                for beat in 0..3 {
                    let start = (beat * 4).to_string();
                    s.ok_in(file, &["add", "clip", &track, "--start", &start, "--notes", "C4 0 1"]);
                    s.ok_in(file, &["commit", "-m", &format!("{track} at {start}")]);
                }
                s.ok_in(file, &["pr", "create"]);
            });
        }
    });
    let requests = s.ok(&["pr", "list"])["requests"].clone();
    assert_eq!(requests.as_array().unwrap().len(), 8);
    // All of them merge at the same moment, into the version in use here.
    std::thread::scope(|scope| {
        for (i, file) in copies.iter().enumerate() {
            let s = &s;
            scope.spawn(move || {
                s.ok_in(file, &["pr", "merge", &(i + 1).to_string()]);
            });
        }
    });
    s.ok(&["update"]);
    let tracks = s.ok(&["outline"])["tracks"].clone();
    assert_eq!(tracks.as_array().unwrap().len(), 11);
    assert_eq!(s.ok(&["status"])["clean"], true);
    let merged = s.ok(&["pr", "list", "--state", "merged"])["requests"].clone();
    assert_eq!(merged.as_array().unwrap().len(), 8);
    s.check();
}

#[test]
fn commits_to_one_version_never_overwrite() {
    let s = Song::new();
    // Tags race for the same names file.
    std::thread::scope(|scope| {
        for i in 0..12 {
            let s = &s;
            scope.spawn(move || s.ok(&["tag", &format!("Mix {i}")]));
        }
    });
    assert_eq!(s.ok(&["tag"])["tags"].as_array().unwrap().len(), 12);
    s.check();
}

#[test]
fn the_lock_of_another_program_is_respected() {
    let s = Song::new();
    let lock = fs::File::options().create(true).truncate(false).write(true).open(s.store().join(".lock")).unwrap();
    lock.lock().unwrap();
    let mut command = s.command(&s.file, &["tag", "Mix"]);
    let out = command.env("MVC_LOCK_SECONDS", "0").output().unwrap();
    assert_eq!(out.status.code(), Some(4), "{}", String::from_utf8_lossy(&out.stdout));
    s.ok(&["status"]);
    drop(lock);
    s.ok(&["tag", "Mix"]);
}

#[test]
fn sharing_through_a_folder() {
    let s = Song::new();
    s.ok(&["tag", "First"]);
    let mine = s.path("Mine.vibe");
    s.ok(&["clone", "Song.vibe", mine.to_str().unwrap()]);
    s.ok_in(&mine, &["set", "bpm", "120"]);
    s.ok_in(&mine, &["commit", "-m", "Tempo"]);
    s.set("Keys/pan", "0.5");
    s.commit("Pan");
    s.fails_in(&mine, &["push"], "stale");
    s.ok_in(&mine, &["pull"]);
    s.ok_in(&mine, &["push"]);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(120.0), json!(0.5)));
    assert_eq!(s.ok_in(&mine, &["push"])["pushed"], json!({}));
    s.check();
}

#[test]
fn sharing_through_a_bundle() {
    let s = Song::new();
    s.ok(&["switch", "-c", "Side"]);
    s.set("bpm", "120");
    s.commit("Tempo");
    s.ok(&["tag", "Quick"]);
    s.ok(&["bundle", "create", "song.mvcbundle"]);
    let mine = s.path("Mine.vibe");
    s.ok(&["clone", "song.mvcbundle", mine.to_str().unwrap(), "-b", "Side"]);
    assert_eq!(s.ok_get(&mine, "bpm"), 120.0);
    assert_eq!(s.ok_in(&mine, &["show", "Quick"])["id"], s.ok(&["show", "Quick"])["id"]);
    // A damaged bundle is refused as a whole.
    let path = s.path("song.mvcbundle");
    let mut data = fs::read(&path).unwrap();
    let middle = data.len() / 2;
    data[middle] ^= 0xff;
    fs::write(&path, data).unwrap();
    let bad = s.path("Bad.vibe");
    assert_ne!(s.run(&["clone", "song.mvcbundle", bad.to_str().unwrap()]).code, 0);
    assert!(!bad.exists());
}

#[test]
fn stopping_a_command_at_any_moment_loses_nothing() {
    let s = Song::new();
    for i in 0..24 {
        let bpm = (60 + i).to_string();
        let args: &[&str] = match i % 3 {
            0 => &["set", "bpm", &bpm],
            1 => &["commit", "--allow-empty", "-m", "Maybe"],
            _ => &["switch", "-c", &bpm, "--carry"],
        };
        let mut child = s.command(&s.file, args).stdout(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5 + i * 3));
        let _ = child.kill();
        child.wait().unwrap();
        s.check();
        s.ok(&["status"]);
    }
    s.set("bpm", "200");
    s.commit("Still works");
    s.check();
}
