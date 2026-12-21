//! Everyday commands, through the program itself.
mod common;
use common::*;
use serde_json::json;
use std::fs;

#[test]
fn commit_status_and_diff() {
    let s = Song::new();
    assert_eq!(s.ok(&["status"])["clean"], true);
    assert_eq!(s.ok(&["commit"])["result"], "unchanged");
    s.set("Keys/Hook/notes/72@0/velocity", "0.5");
    s.set("bpm", "104");
    s.ok(&["add", "note", "Bass/Line", "C2 2 1 0.7"]);
    let status = s.ok(&["status"]);
    assert_eq!(status["clean"], false);
    assert_eq!(Song::labels(&status), ["tempo", "Keys / Hook / C5 at beat 0", "Bass / Line / C2 at beat 2"]);
    let done = s.ok(&["commit"]);
    assert_eq!(done["summary"], "tempo 100 to 104, Changed Keys / Hook / C5 at beat 0 and 1 more");
    assert_eq!(s.ok(&["status"])["clean"], true);
    assert_eq!(Song::labels(&s.ok(&["show"])).len(), 3);
    assert_eq!(s.run(&["diff", "HEAD~1", "--exit-code"]).code, 1);
    assert_eq!(s.run(&["diff", "HEAD", "--exit-code"]).code, 0);
    assert_eq!(s.ok(&["log"])["checkpoints"].as_array().unwrap().len(), 2);
    s.check();
}

#[test]
fn commit_only_some_parts() {
    let s = Song::new();
    s.set("bpm", "120");
    s.set("Keys/pan", "-0.5");
    s.set("Keys/Hook/name", "Chorus");
    s.ok(&["commit", "-m", "Pan", "--only", "Keys/pan"]);
    assert_eq!(Song::labels(&s.ok(&["show"])), ["Keys / pan"]);
    assert_eq!(Song::labels(&s.ok(&["status"])), ["tempo", "Keys / Chorus / name"]);
    s.ok(&["commit", "--amend", "-m", "Pan and tempo", "--only", "bpm"]);
    // Amending with a filter starts from the tip, so both parts are in it.
    assert_eq!(Song::labels(&s.ok(&["diff", "HEAD~1..HEAD"])), ["tempo", "Keys / pan"]);
    assert_eq!(s.ok(&["log"])["checkpoints"].as_array().unwrap().len(), 2);
    s.check();
}

#[test]
fn versions_tags_and_names() {
    let s = Song::new();
    s.ok(&["tag", "First mix"]);
    s.ok(&["switch", "-c", "Faster"]);
    s.set("bpm", "140");
    let tip = s.commit("Faster");
    s.ok(&["switch", "Main"]);
    assert_eq!(s.get("bpm"), 100.0);
    for name in ["Faster", &tip, &tip[..10]] {
        assert_eq!(s.ok(&["show", name])["id"], tip.as_str());
    }
    assert_eq!(s.ok(&["show", "Faster~1"])["id"], s.ok(&["show", "First mix"])["id"]);
    s.fails(&["show", "Faster~2"], "not_found");
    s.fails(&["branch", "a/b"], "usage");
    s.fails(&["branch", "First mix"], "refused");
    s.fails(&["branch", "-d", "Main"], "refused");
    s.fails(&["branch", "-d", "Faster"], "refused");
    s.ok(&["branch", "-d", "Faster", "--force"]);
    s.fails(&["show", "Faster"], "not_found");
    assert_eq!(s.ok(&["branch", "--deleted"])["deleted"][0]["name"], "Faster");
    s.ok(&["branch", "--recover", "Faster"]);
    s.ok(&["branch", "--rename", "Faster", "Uptempo"]);
    assert_eq!(s.ok(&["show", "Uptempo"])["id"], tip.as_str());
    s.ok(&["branch", "--rename", "Main", "Trunk"]);
    assert_eq!(s.ok(&["status"])["version"], "Trunk");
    s.ok(&["tag", "-d", "First mix"]);
    s.check();
}

#[test]
fn switching_protects_changes() {
    let s = Song::new();
    s.ok(&["branch", "Other"]);
    s.set("bpm", "120");
    s.fails(&["switch", "Other"], "unsaved");
    s.ok(&["switch", "Other", "--carry"]);
    assert_eq!(s.get("bpm"), 120.0);
    s.ok(&["switch", "Main", "--discard"]);
    assert_eq!(s.get("bpm"), 100.0);
    s.ok(&["undo"]);
    assert_eq!((s.get("bpm"), s.ok(&["status"])["version"].clone()), (json!(120.0), json!("Other")));
}

#[test]
fn restore_and_reset() {
    let s = Song::new();
    s.set("bpm", "120");
    s.set("Keys/pan", "0.5");
    s.ok(&["restore", "Keys/pan"]);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(120.0), json!(0.0)));
    s.commit("Tempo");
    s.ok(&["rm", "Drums"]);
    s.commit("No drums");
    s.ok(&["restore", "Drums", "--from", "HEAD~1"]);
    assert_eq!(s.get("Drums/Beat/notes").as_array().unwrap().len(), 1);
    s.ok(&["reset", "HEAD~1"]);
    assert_eq!(s.ok(&["status"])["clean"], true);
    s.ok(&["undo"]);
    assert_eq!(s.ok(&["show"])["summary"], "No drums");
    // What the file held before the reset comes back too.
    assert_eq!(Song::labels(&s.ok(&["status"])), ["Drums"]);
    s.ok(&["reset", "--soft", "HEAD~2"]);
    assert_eq!(s.get("bpm"), 120.0);
    fs::remove_file(&s.file).unwrap();
    assert_eq!(s.ok(&["status"])["missing"], true);
    s.ok(&["restore"]);
    assert_eq!(s.get("bpm"), 100.0);
}

#[test]
fn undo_and_redo_walk_back_and_forth() {
    let s = Song::new();
    for bpm in ["110", "120"] {
        s.set("bpm", bpm);
        s.commit(bpm);
    }
    s.ok(&["undo"]);
    assert_eq!(s.ok(&["show"])["summary"], "110");
    assert_eq!(s.get("bpm"), 120.0);
    s.ok(&["undo"]);
    assert_eq!(s.get("bpm"), 110.0);
    s.ok(&["redo"]);
    s.ok(&["redo"]);
    assert_eq!(s.ok(&["show"])["summary"], "120");
    assert_eq!(s.ok(&["status"])["clean"], true);
    s.fails(&["redo"], "not_found");
    s.ok(&["undo"]);
    s.set("bpm", "130");
    // A new change replaces what could be redone.
    s.fails(&["redo"], "not_found");
    s.check();
}

#[test]
fn stash_keeps_changes_aside() {
    let s = Song::new();
    s.fails(&["stash", "pop"], "not_found");
    s.set("bpm", "120");
    s.set("Keys/pan", "0.5");
    s.ok(&["stash", "push", "-m", "Pan", "--only", "Keys/pan"]);
    assert_eq!(Song::labels(&s.ok(&["status"])), ["tempo"]);
    s.commit("Tempo");
    assert_eq!(Song::labels(&s.ok(&["stash", "show"])), ["Keys / pan"]);
    s.ok(&["stash", "pop"]);
    assert_eq!(Song::labels(&s.ok(&["status"])), ["Keys / pan"]);
    assert_eq!(s.ok(&["stash", "list"])["stashes"], json!([]));
    s.check();
}

#[test]
fn revert_pick_and_rebase() {
    let s = Song::new();
    s.set("bpm", "120");
    s.commit("Tempo");
    s.set("Keys/pan", "0.5");
    s.commit("Pan");
    s.ok(&["revert", "HEAD~1"]);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(100.0), json!(0.5)));
    assert_eq!(s.ok(&["show"])["summary"], "Reverted: Tempo");

    s.ok(&["switch", "-c", "Side", "--from", "HEAD~3"]);
    s.ok(&["--agent", "Mixer", "--model", "m1", "add", "clip", "Drums", "--name", "Fill", "--start", "4"]);
    s.ok(&["--agent", "Mixer", "--model", "m1", "commit", "-m", "Fill"]);
    s.set("Bass/volume_db", "-3");
    s.commit("Bass");
    s.ok(&["switch", "Main"]);
    s.ok(&["cherry-pick", "Side~1"]);
    let picked = s.ok(&["show"]);
    assert_eq!((&picked["summary"], &picked["author"]["title"]), (&json!("Fill"), &json!("Mixer")));
    assert_eq!(s.get("Bass/volume_db"), -6.0);

    s.ok(&["switch", "Side"]);
    s.ok(&["rebase", "Main"]);
    // The picked change is already there, so only one checkpoint remains.
    assert_eq!(s.ok(&["log", "Main..Side"])["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!((s.get("Keys/pan"), s.get("Bass/volume_db")), (json!(0.5), json!(-3.0)));
    s.ok(&["undo"]);
    assert_eq!(s.get("Keys/pan"), 0.0);
    s.check();
}

#[test]
fn history_questions() {
    let s = Song::new();
    s.set("Keys/Hook/notes/72@0/velocity", "0.5");
    let edit = s.commit("Softer");
    s.set("bpm", "120");
    s.ok(&["--author", "Ada", "commit", "-m", "Faster"]);
    let find = |args: &[&str]| -> Vec<String> {
        let rows = s.ok(args)["checkpoints"].as_array().unwrap().clone();
        rows.iter().map(|r| r["summary"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(find(&["log", "--only", "Keys/Hook"]), ["Softer", "Start"]);
    assert_eq!(find(&["log", "--by", "ada"]), ["Faster"]);
    assert_eq!(find(&["log", "--grep", "soft"]), ["Softer"]);
    assert_eq!(find(&["log", "-n", "1"]), ["Faster"]);
    assert_eq!(find(&["log", "HEAD~2..HEAD"]), ["Faster", "Softer"]);
    let blame = s.ok(&["blame"]);
    let who = |key: &str| {
        let parts = blame["parts"].as_array().unwrap();
        parts.iter().find(|p| p["key"] == key).unwrap()["summary"].as_str().unwrap().to_owned()
    };
    assert_eq!(who("/bpm"), "Faster");
    assert_eq!(who(&format!("/tracks/{KEYS}/clips/{HOOK}")), "Softer");
    assert_eq!(who(&format!("/tracks/{KEYS}/clips/{INTRO}")), "Start");
    let notes = s.ok(&["blame", "Keys/Hook/notes"]);
    assert_eq!(notes["parts"][0]["id"], s.ok(&["show", "HEAD~2"])["id"]);
    assert_eq!(notes["parts"][1]["id"], edit.as_str());
}

#[test]
fn bisect_finds_the_first_bad_checkpoint() {
    let s = Song::new();
    let mut ids = vec![];
    for bpm in 101..=112 {
        s.set("bpm", &bpm.to_string());
        ids.push(s.commit(&format!("At {bpm}")))
    }
    let mut result = s.ok(&["bisect", "start", "HEAD", "HEAD~12"]);
    let mut steps = 0;
    while result["result"] == "testing" {
        let verdict = if s.get("bpm").as_f64().unwrap() >= 108. { "bad" } else { "good" };
        result = s.ok(&["bisect", verdict]);
        steps += 1;
    }
    assert_eq!(result["summary"], "At 108");
    assert!(steps <= 4, "{steps}");
    s.fails(&["commit"], "refused");
    s.ok(&["bisect", "reset"]);
    assert_eq!(s.get("bpm"), 112.0);
    assert_eq!(s.ok(&["status"])["clean"], true);
}

#[test]
fn edits_from_the_command_line() {
    let s = Song::new();
    let bus = s.ok(&["add", "track", "Drum bus", "--bus"])["key"].as_str().unwrap().to_owned();
    s.set("Drums/routing/output", "Drum bus");
    assert_eq!(s.get("Drums/routing/output"), 3);
    s.fails(&["set", "Keys/routing/output", "Bass"], "invalid");
    // Routing follows the track when positions change.
    s.ok(&["rm", "Bass"]);
    assert_eq!(s.get("Drums/routing/output"), 2);
    s.ok(&["mv", &bus, "--position", "1"]);
    assert_eq!(s.get("Drums/routing/output"), 0);
    s.ok(&["mv", "Keys/Hook", "--start", "8"]);
    assert_eq!(s.get("Keys/Hook/start"), 8.0);
    s.ok(&["add", "point", "Keys", "volume", "0", "-12"]);
    s.ok(&["add", "point", "Keys", "volume", "4", "-6", "--curve", "smooth"]);
    assert_eq!(s.get("Keys/automation/volume/points/4/curve"), "smooth");
    s.ok(&["add", "lyric", "Snow on the wire", "2"]);
    s.ok(&["rm", "cues/Verse"]);
    s.fails(&["set", "bpm", "900"], "invalid");
    s.fails(&["set", "Nothing/pan", "0"], "not_found");
    s.fails(&["add", "note", "Keys/Hook", "C4 9 1"], "invalid");
    s.commit("Edits");
    s.check();
}

#[test]
fn recordings_travel_with_the_song() {
    let s = Song::new();
    let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/demo.vibe-versions/audio");
    let file = walk(demo.as_ref()).remove(0);
    let wav = s.path("Bell.wav");
    fs::copy(&file, &wav).unwrap();
    s.ok(&["add", "audio", "Bell.wav", "--start", "4"]);
    // A tenth of a second at 100 BPM.
    let length = s.get("Bell/Bell/length").as_f64().unwrap();
    assert!((length - 1. / 6.).abs() < 1e-6, "{length}");
    s.commit("Bell");
    s.ok(&["switch", "-c", "No bell", "--from", "HEAD~1"]);
    assert_eq!(s.ok(&["outline"])["recordings"], 0);
    s.ok(&["switch", "Main"]);
    s.ok(&["export", "out.vibe"]);
    let exported: serde_json::Value = serde_json::from_slice(&fs::read(s.path("out.vibe")).unwrap()).unwrap();
    use base64::{Engine, engine::general_purpose::STANDARD};
    assert_eq!(STANDARD.decode(exported["samples"][0].as_str().unwrap()).unwrap(), fs::read(wav).unwrap());
    s.ok(&["export", "out.mid"]);
    assert_eq!(&fs::read(s.path("out.mid")).unwrap()[..4], b"MThd");
    s.fails(&["export", "out.mid"], "refused");
    s.check();
}
fn walk(folder: &std::path::Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(folder)
        .unwrap()
        .flat_map(|e| {
            let path = e.unwrap().path();
            if path.is_dir() { walk(&path) } else { vec![path] }
        })
        .collect()
}

#[test]
fn mistakes_are_reported_for_programs() {
    let s = Song::bare();
    s.fails(&["status"], "not_found");
    s.fails(&["frobnicate"], "usage");
    fs::write(&s.file, "not a song").unwrap();
    s.fails(&["init"], "invalid");
    assert!(!s.store().exists(), "a failed init leaves nothing behind");
}

#[test]
fn batch_runs_many_commands() {
    use std::io::Write;
    let s = Song::new();
    let mut child = s
        .command(&s.file, &["batch"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let input = "set bpm 120\n# a comment\n[\"commit\",\"-m\",\"From a batch\"]\nswitch Nowhere\nset bpm 90\n";
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let lines: Vec<serde_json::Value> =
        String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((lines.len(), out.status.code()), (3, Some(1)));
    assert_eq!(lines[1]["summary"], "From a batch");
    assert_eq!(lines[2]["error"]["kind"], "not_found");
    assert_eq!(s.get("bpm"), 120.0);
}

#[test]
fn collection_removes_only_what_nothing_reaches() {
    let s = Song::new();
    s.set("bpm", "150");
    s.commit("Gone soon");
    s.ok(&["reset", "HEAD~1"]);
    assert_eq!(s.ok(&["gc"])["files"], 0);
    s.ok(&["undo"]);
    s.ok(&["undo"]);
    s.ok(&["undo"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let removed = s.ok(&["gc", "--days", "0"]);
    assert!(removed["files"].as_u64().unwrap() >= 2, "{removed}");
    s.check();
    assert_eq!(s.ok(&["status"])["clean"], true);
}
