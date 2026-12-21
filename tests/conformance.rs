//! The conformance suite in `conformance/`, run against this implementation.
use mvc::{Store, check, json, log, song, store};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "../examples/write_store.rs"]
mod write_store;

fn suite(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("conformance").join(name)
}
fn read(name: &str) -> Value {
    json::parse(&fs::read(suite(name)).unwrap()).unwrap()
}
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target)
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn canonical_json() {
    for case in read("canonical.json").as_array().unwrap() {
        let value = json::parse(case["input"].as_str().unwrap().as_bytes()).unwrap();
        let text = String::from_utf8(json::canonical(&value)).unwrap();
        assert_eq!(text, case["canonical"].as_str().unwrap(), "{}", case["name"]);
    }
}

#[test]
fn logs() {
    for case in read("logs.json").as_array().unwrap() {
        let result = log::check(&case["log"]);
        assert_eq!(result.is_ok(), case["valid"] == true, "{}: {result:?}", case["name"]);
    }
}

/// The roots come from Vibe itself.
#[test]
fn songs() {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::create(folder.path()).unwrap();
    for case in read("songs.json").as_array().unwrap() {
        let bytes = fs::read(suite(case["file"].as_str().unwrap())).unwrap();
        let root = song::import(&store, &bytes, None).unwrap();
        assert_eq!(root, case["root"].as_str().unwrap(), "{}", case["name"]);
        song::validate(&store, &root).unwrap();
        // What we write means the same song.
        let again = song::import(&store, &song::export(&store, &root).unwrap(), None).unwrap();
        assert_eq!(root, again, "{}", case["name"]);
    }
}

#[test]
fn demo_store() {
    let report = check::check(&suite("demo.vibe-versions")).unwrap();
    assert_eq!(
        report,
        json!({
            "kind": "store", "checkpoints": 6, "versions": 2, "tags": 1, "objects": 20, "recordings": 1,
            "noncanonical_objects": 0,
        })
    );
    let store = Store::open(suite("demo.vibe-versions")).unwrap();
    let log = log::derive(&store).unwrap();
    assert_eq!(log, read("demo.log.json"));
    let file = fs::read_to_string(suite("demo.log.json")).unwrap();
    assert_eq!(log::pretty(&log).unwrap(), file.trim_end());
    log::check(&log).unwrap();
}

#[test]
fn the_example_writes_the_demo_store() {
    let folder = tempfile::tempdir().unwrap();
    write_store::write_demo(folder.path()).unwrap();
    check::check(folder.path()).unwrap();
    let written = Store::open(folder.path()).unwrap().refs().unwrap();
    assert_eq!(written, Store::open(suite("demo.vibe-versions")).unwrap().refs().unwrap());
}

/// Replace a checkpoint's song, to test one rule at a time.
fn with_song(folder: &Path, change: impl Fn(&Store, &mut Value)) {
    let store = Store::open(folder).unwrap();
    let refs = store.refs().unwrap();
    let node = store.checkpoint(&refs["tag/First mix"]).unwrap();
    let mut song = (*store.get(node["root"].as_str().unwrap()).unwrap()).clone();
    change(&store, &mut song);
    let root = store.put(song);
    let id = store.record_checkpoint(&[], &root, &json!({"kind": "musician"}), "Changed");
    store
        .transact("test", |refs| {
            refs.insert("Main".into(), id);
            Ok(())
        })
        .unwrap()
}
fn edit_part(store: &Store, hash: &mut Value, change: impl Fn(&mut Value)) {
    let mut part = (*store.get(hash.as_str().unwrap()).unwrap()).clone();
    change(&mut part);
    *hash = store.put(part).into()
}

#[test]
fn damaged_stores_are_rejected() {
    let main = Store::open(suite("demo.vibe-versions")).unwrap().refs().unwrap()["Main"].clone();
    let names = |folder: &Path, name: &str, value: &str| {
        let path = folder.join("versions.json");
        let mut refs: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        refs[name] = value.into();
        fs::write(path, refs.to_string()).unwrap()
    };
    let clip = |s: &Store, song: &mut Value, change: &dyn Fn(&mut Value)| {
        edit_part(s, &mut song["tracks"][0], |t| edit_part(s, &mut t["clips"][0], change))
    };
    type Damage<'a> = (&'a str, &'a str, Box<dyn Fn(&Path) + 'a>);
    let cases: Vec<Damage> = vec![
        ("missing FORMAT", "FORMAT", Box::new(|f| fs::remove_file(f.join("FORMAT")).unwrap())),
        ("newer FORMAT", "Unsupported format", Box::new(|f| fs::write(f.join("FORMAT"), "vibe-versions 2").unwrap())),
        ("HEAD without a version", "HEAD", Box::new(|f| names(f, "HEAD", "Gone"))),
        ("invalid version name", "a~b", Box::new(|f| names(f, "a~b", &main))),
        ("reference that is not a hash", "invalid format", Box::new(|f| names(f, "Main", &main.to_uppercase()))),
        ("reference to a missing checkpoint", "Missing content", Box::new(|f| names(f, "Main", &"0".repeat(64)))),
        (
            "replaced object",
            "Damaged object",
            Box::new(|f| fs::write(f.join(store::object_path(&main)), store::compress(b"{}").unwrap()).unwrap()),
        ),
        ("missing recording", "Missing content", Box::new(|f| fs::remove_dir_all(f.join("audio")).unwrap())),
        (
            "unsorted notes",
            "Unsorted notes",
            Box::new(|f| with_song(f, |s, song| clip(s, song, &|c| c["notes"].as_array_mut().unwrap().reverse()))),
        ),
        (
            "invalid note order",
            "Invalid note order",
            Box::new(|f| with_song(f, |s, song| clip(s, song, &|c| c["order"] = json!([0, 1, 3])))),
        ),
        (
            "repeated ID",
            "Repeated ID",
            Box::new(|f| with_song(f, |s, song| clip(s, song, &|c| c["id"] = "0000000000000001".into()))),
        ),
        (
            "routing to a missing track",
            "Routing",
            Box::new(|f| {
                with_song(f, |s, song| edit_part(s, &mut song["tracks"][0], |t| t["routing"]["duck"] = 9.into()))
            }),
        ),
        ("unlisted recording", "Unlisted recording", Box::new(|f| with_song(f, |_, song| song["samples"] = json!([])))),
        (
            "a kind in the wrong place",
            "is not a cue",
            Box::new(|f| with_song(f, |_, song| song["cues"][0] = song["tracks"][0].clone())),
        ),
    ];
    for (name, expected, damage) in cases {
        let folder = tempfile::tempdir().unwrap();
        copy(&suite("demo.vibe-versions"), folder.path());
        damage(folder.path());
        let error = check::check(folder.path()).expect_err(name).to_string();
        assert!(error.contains(expected), "{name}: {error}");
    }
}

#[test]
fn an_empty_folder_is_an_empty_history() {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::open(folder.path()).unwrap();
    assert_eq!(store.refs().unwrap()["HEAD"], "Main");
    assert_eq!(check::check(folder.path()).unwrap()["checkpoints"], 0);
}
