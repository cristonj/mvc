//! Combining versions and settling conflicts.
mod common;
use common::*;
use serde_json::{Value, json};

/// Two versions that start from the same song.
fn split(ours: &[&[&str]], theirs: &[&[&str]]) -> Song {
    let s = Song::new();
    s.ok(&["switch", "-c", "Side"]);
    for edit in theirs {
        s.ok(edit);
    }
    s.commit("Side");
    s.ok(&["switch", "Main"]);
    for edit in ours {
        s.ok(edit);
    }
    if !ours.is_empty() {
        s.commit("Ours");
    }
    s
}
fn conflicts(value: &Value) -> Vec<(String, String)> {
    let all = value["conflicts"].as_array().unwrap();
    all.iter().map(|c| (c["label"].as_str().unwrap().into(), c["reason"].as_str().unwrap().into())).collect()
}
fn stopped(s: &Song, args: &[&str]) -> Vec<(String, String)> {
    let out = s.run(args);
    assert_eq!((out.code, &out.value["result"]), (3, &json!("conflicts")), "{}", out.text);
    conflicts(&out.value)
}
fn clips(s: &Song, track: &str) -> Vec<(String, f64)> {
    let clips = s.get(&format!("{track}/clips"));
    let clips = clips.as_array().unwrap();
    clips.iter().map(|c| (c["name"].as_str().unwrap().into(), c["start"].as_f64().unwrap())).collect()
}

#[test]
fn separate_changes_combine() {
    let s = split(
        &[&["set", "bpm", "110"], &["add", "note", "Keys/Hook", "E5 2 1"], &["rm", "cues/Verse"]],
        &[
            &["set", "Keys/Hook/notes/72@0/velocity", "0.4"],
            &["set", "Keys/pan", "0.5"],
            &["mv", "Keys/Intro", "--start", "12"],
            &["add", "track", "Pad", "--sound", "pad"],
        ],
    );
    let before = s.ok(&["show"])["id"].clone();
    let dry = s.ok(&["merge", "Side", "--dry-run"]);
    assert_eq!((dry["conflicts"].clone(), &s.ok(&["show"])["id"]), (Value::Null, &before));
    s.ok(&["merge", "Side"]);
    let merged = s.ok(&["show"]);
    assert_eq!(merged["parents"].as_array().unwrap().len(), 2);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(110.0), json!(0.5)));
    assert_eq!(clips(&s, "Keys"), [("Intro".into(), 12.), ("Hook".into(), 4.)]);
    assert_eq!(s.get("Keys/Hook/notes").as_array().unwrap().len(), 3);
    assert_eq!(s.get("Keys/Hook/notes/72@0/velocity"), 0.4);
    assert_eq!(s.get("cues"), json!([]));
    assert_eq!(s.ok(&["outline"])["tracks"].as_array().unwrap().len(), 4);
    assert_eq!(s.ok(&["merge", "Side"])["result"], "up_to_date");
    s.ok(&["branch", "-d", "Side"]);
    s.check();
}

#[test]
fn moving_forward_needs_no_merge() {
    let s = split(&[], &[&["set", "bpm", "110"]]);
    let side = s.ok(&["show", "Side"])["id"].clone();
    s.ok(&["merge", "Side", "--ff-only"]);
    assert_eq!(s.ok(&["show"])["id"], side);
    s.ok(&["undo"]);
    s.ok(&["merge", "Side", "--no-ff"]);
    assert_eq!(s.ok(&["show"])["parents"].as_array().unwrap().len(), 2);

    let s = split(&[&["set", "bpm", "120"]], &[&["set", "Keys/pan", "0.5"]]);
    s.fails(&["merge", "Side", "--ff-only"], "refused");
    s.ok(&["merge", "Side", "--squash", "-m", "Pan"]);
    assert_eq!(s.ok(&["show"])["parents"].as_array().unwrap().len(), 1);
    assert_eq!(s.get("Keys/pan"), 0.5);
}

#[test]
fn a_conflict_waits_for_answers() {
    let s = split(
        &[&["set", "bpm", "110"], &["set", "Keys/pan", "-0.5"], &["set", "Bass/drive", "0.1"]],
        &[&["set", "bpm", "130"], &["set", "Keys/pan", "0.5"], &["set", "Drums/drive", "0.3"]],
    );
    let open = stopped(&s, &["merge", "Side"]);
    assert_eq!(open, [("tempo".into(), "value".into()), ("Keys / pan".into(), "value".into())]);
    s.fails(&["commit"], "refused");
    assert_eq!(s.ok(&["status"])["operation"], "merge");
    let c = &s.ok(&["conflicts"])["conflicts"][0];
    assert_eq!((&c["base"], &c["ours"], &c["theirs"]), (&json!(100.0), &json!(110.0), &json!(130.0)));
    // Everything else is already in the song file.
    assert_eq!((s.get("Drums/drive"), s.get("Bass/drive")), (json!(0.3), json!(0.1)));
    s.ok(&["resolve", "bpm", "--value", "120"]);
    assert_eq!(s.run(&["continue"]).code, 3);
    s.ok(&["resolve", "--all", "--theirs"]);
    s.ok(&["continue"]);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(120.0), json!(0.5)));
    assert_eq!(s.ok(&["status"])["clean"], true);
    // The whole merge is one step back.
    s.ok(&["undo"]);
    assert_eq!((s.ok(&["show"])["summary"].clone(), s.get("bpm")), (json!("Ours"), json!(110.0)));
    s.check();
}

#[test]
fn abort_puts_the_song_back() {
    let s = split(&[&["set", "bpm", "110"]], &[&["set", "bpm", "130"], &["rm", "Drums"]]);
    let (tip, file) = (s.ok(&["show"])["id"].clone(), std::fs::read(&s.file).unwrap());
    stopped(&s, &["merge", "Side"]);
    assert_ne!(std::fs::read(&s.file).unwrap(), file);
    s.ok(&["abort"]);
    assert_eq!((s.ok(&["show"])["id"].clone(), s.get("bpm")), (tip, json!(110.0)));
    assert_eq!(s.ok(&["status"])["clean"], true);
    s.fails(&["abort"], "not_found");
}

#[test]
fn an_edit_can_be_the_answer() {
    let s = split(&[&["set", "bpm", "110"]], &[&["set", "bpm", "130"]]);
    stopped(&s, &["merge", "Side"]);
    s.set("bpm", "90");
    s.ok(&["continue", "--use-file"]);
    assert_eq!((s.get("bpm"), s.ok(&["status"])["clean"].clone()), (json!(90.0), json!(true)));
}

#[test]
fn one_command_answers() {
    for (args, bpm) in [
        (vec!["-X", "ours"], 110.),
        (vec!["-X", "theirs"], 130.),
        (vec!["--resolve", "bpm=base"], 100.),
        (vec!["--resolve", "bpm=125"], 125.),
    ] {
        let s = split(&[&["set", "bpm", "110"]], &[&["set", "bpm", "130"]]);
        s.ok(&[&["merge", "Side"], &args[..]].concat());
        assert_eq!(s.get("bpm"), bpm);
    }
}

#[test]
fn removed_and_changed() {
    let build = || split(&[&["rm", "Keys/Hook"]], &[&["set", "Keys/Hook/name", "Chorus"]]);
    let s = build();
    assert_eq!(stopped(&s, &["merge", "Side"]), [("Keys / Chorus".into(), "removed".into())]);
    s.ok(&["resolve", "Keys/Chorus", "--ours"]);
    s.ok(&["continue"]);
    assert_eq!(clips(&s, "Keys"), [("Intro".into(), 0.)]);
    let s = build();
    s.ok(&["merge", "Side", "-X", "theirs"]);
    assert_eq!(clips(&s, "Keys"), [("Intro".into(), 0.), ("Chorus".into(), 4.)]);
    // Removing something both sides left alone is no conflict.
    let s = split(&[&["rm", "Drums"]], &[&["set", "bpm", "90"]]);
    s.ok(&["merge", "Side"]);
    s.fails(&["get", "Drums"], "not_found");
}

#[test]
fn clips_in_the_same_place() {
    let add = |name: &'static str, pitch: &'static str| {
        vec!["add", "clip", "Bass", "--name", name, "--start", "4", "--length", "4", "--notes", pitch]
    };
    let (a, b) = (add("Mine", "C2 0 1"), add("Yours", "G2 0 1"));
    let build = || split(&[&a], &[&b]);
    let names = |s: &Song| clips(s, "Bass").into_iter().map(|(n, _)| n).collect::<Vec<_>>();
    let s = build();
    let open = stopped(&s, &["merge", "Side"]);
    assert_eq!((open.len(), open[0].1.as_str()), (1, "overlap"));
    s.ok(&["resolve", "--all", "--both"]);
    s.ok(&["continue"]);
    assert_eq!(names(&s), ["Line", "Mine"]);
    let tracks = s.ok(&["outline"])["tracks"].clone();
    let extra = tracks.as_array().unwrap().iter().find(|t| t["name"].as_str().unwrap().contains("alternates")).unwrap();
    assert_eq!((&extra["clips"][0]["muted"], &extra["clips"][0]["name"]), (&json!(true), &json!("Yours")));
    s.check();
    for (side, left) in [("ours", vec!["Line", "Mine"]), ("theirs", vec!["Line", "Yours"])] {
        let s = build();
        s.ok(&["merge", "Side", "-X", side]);
        assert_eq!(names(&s), left);
        s.check();
    }
    let s = build();
    stopped(&s, &["merge", "Side"]);
    s.ok(&["resolve", "--all", "--keep"]);
    s.ok(&["continue"]);
    assert_eq!(names(&s).len(), 3);
}

#[test]
fn the_same_change_twice_is_no_conflict() {
    let edits: &[&[&str]] = &[&["set", "bpm", "120"], &["rm", "Drums"], &["add", "note", "Keys/Hook", "E5 2 1"]];
    let s = split(edits, edits);
    s.ok(&["merge", "Side"]);
    assert_eq!(s.get("Keys/Hook/notes").as_array().unwrap().len(), 3);
}

#[test]
fn only_some_parts_of_a_version() {
    let s = split(&[&["set", "Bass/pan", "0.1"]], &[&["set", "bpm", "130"], &["set", "Keys/pan", "0.5"]]);
    s.ok(&["merge", "Side", "--only", "Keys"]);
    assert_eq!((s.get("bpm"), s.get("Keys/pan")), (json!(100.0), json!(0.5)));
}

#[test]
fn several_versions_at_once() {
    let s = Song::new();
    for (version, key, value) in [("A", "Keys/pan", "0.1"), ("B", "Bass/pan", "0.2"), ("C", "Drums/pan", "0.3")] {
        s.ok(&["switch", "-c", version, "--from", "Main"]);
        s.set(key, value);
        s.commit(version);
    }
    s.ok(&["switch", "Main"]);
    s.ok(&["merge", "A", "B", "C"]);
    assert_eq!([s.get("Keys/pan"), s.get("Bass/pan"), s.get("Drums/pan")], [json!(0.1), json!(0.2), json!(0.3)]);
    for version in ["A", "B", "C"] {
        s.ok(&["branch", "-d", version]);
    }
    s.check();
}

#[test]
fn versions_that_crossed() {
    // Each version merges the other's first checkpoint, so two shared checkpoints are equally good.
    let s = split(&[&["set", "Keys/pan", "0.1"]], &[&["set", "Bass/pan", "0.2"]]);
    s.ok(&["branch", "Main one"]);
    s.ok(&["branch", "Side one", "Side"]);
    s.ok(&["merge", "Side one"]);
    s.ok(&["switch", "Side"]);
    s.ok(&["merge", "Main one"]);
    s.set("Bass/pan", "0.4");
    s.commit("Side two");
    assert_eq!(s.ok(&["merge-base", "Main", "Side"])["bases"].as_array().unwrap().len(), 2);
    s.ok(&["switch", "Main"]);
    s.set("Keys/pan", "0.3");
    s.commit("Main two");
    s.ok(&["merge", "Side"]);
    assert_eq!((s.get("Keys/pan"), s.get("Bass/pan")), (json!(0.3), json!(0.4)));
}

#[test]
fn a_pick_can_conflict_halfway() {
    let s = split(&[&["set", "bpm", "110"]], &[&["set", "Keys/pan", "0.5"]]);
    s.ok(&["switch", "Side"]);
    s.set("bpm", "130");
    s.commit("Tempo");
    s.set("Bass/pan", "0.5");
    s.commit("Bass");
    s.ok(&["switch", "Main"]);
    let tip = s.ok(&["show"])["id"].clone();
    assert_eq!(stopped(&s, &["pick", "Side~3..Side"]), [("tempo".into(), "value".into())]);
    s.ok(&["resolve", "bpm", "--theirs"]);
    s.ok(&["continue"]);
    assert_eq!(s.ok(&["log", "-n", "3"])["checkpoints"][2]["summary"], "Side");
    assert_eq!((s.get("bpm"), s.get("Bass/pan")), (json!(130.0), json!(0.5)));
    s.ok(&["undo"]);
    assert_eq!(s.ok(&["show"])["id"], tip);
}
