//! Reading and writing `.vibe` files, and the rules a whole song must follow.
//!
//! The field lists, defaults, limits and file layout follow Vibe's model and
//! file code (MIT, <https://github.com/cristonj/Vibe-DAW>), so that both
//! programs give the same song the same hash.
use crate::{
    error::{fail, need},
    json::{self, Object, list, number, strings, text},
    store::Store,
};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ops::RangeInclusive,
    sync::{Arc, LazyLock},
};

pub const BEATS: f64 = 4096.;
pub const TRACKS: usize = 48;
const PLAIN_FILE: u64 = 2;
const EXTENDED_FILE: u64 = 3;
const MODERN_FILE: u64 = 4;

#[derive(Deserialize)]
struct Document<'a> {
    format: String,
    version: u64,
    project: Value,
    #[serde(default)]
    insert_ids: Vec<Vec<String>>,
    #[serde(borrow, default)]
    samples: Vec<&'a RawValue>,
}

// Numbers

/// Members that hold a single-precision number, wherever they appear.
fn is_float(parent: &str, name: &str) -> bool {
    static NAMES: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        "bpm start swing loop_start loop_end master_db beat value volume_db pan cutoff drive delay \
         space amount release length duration velocity offset gain_db semitones fade_in fade_out \
         bend_from bend_to pressure timbre stretch formant source_bpm source end crossfade \
         velocity_low velocity_high tune attack decay sustain high_pass freq q threshold_db ratio \
         attack_ms release_ms knee_db makeup_db mix hold_ms floor_db beats feedback low_cut \
         high_cut predelay_ms size damping width limiter_db grid"
            .split_whitespace()
            .collect()
    });
    NAMES.contains(name) || (name == "pitch" && parent == "time")
}

/// The shortest decimal that identifies the nearest single.
pub fn single(v: f64) -> f64 {
    // Up to six digits always survive, so most values need no formatting.
    let scaled = v * 1000.;
    if scaled.abs() < 1e6 && scaled.round() / 1000. == v {
        return v;
    }
    let near = v as f32;
    if near.is_finite() { near.to_string().parse().unwrap_or(v) } else { v }
}

fn float(v: &mut Value) {
    if let Some(n) = v.as_f64() {
        *v = single(n).into()
    }
}

/// Write numbers the way a single-precision writer does.
pub fn normalize(parent: &str, value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (name, v) in map.iter_mut() {
                match (name.as_str(), &mut *v) {
                    (n, Value::Number(_)) if is_float(parent, n) => float(v),
                    ("sends", Value::Array(sends)) => sends.iter_mut().filter_map(|s| s.get_mut(1)).for_each(float),
                    ("steps", Value::Array(steps)) => {
                        steps.iter_mut().filter_map(Value::as_array_mut).flatten().for_each(float)
                    }
                    // Plug-in settings are pairs of a parameter and a double.
                    ("settings", Value::Array(pairs)) => {
                        for v in pairs.iter_mut().filter_map(|p| p.get_mut(1)) {
                            if let Some(n) = v.as_f64() {
                                *v = n.into()
                            }
                        }
                    }
                    ("notes", Value::Array(notes)) => notes.iter_mut().for_each(|n| match n {
                        Value::Array(row) => row.iter_mut().enumerate().for_each(|(i, v)| match i {
                            0 => {}
                            1..=3 => float(v),
                            _ => normalize("expression", v),
                        }),
                        n => normalize("note", n),
                    }),
                    (n, v) if !n.starts_with("x-") => normalize(n, v),
                    _ => {}
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| normalize(parent, v)),
        _ => {}
    }
}

// Defaults

type Table = LazyLock<Object>;
macro_rules! table {
    ($name:ident, $($json:tt)+) => {
        static $name: Table = LazyLock::new(|| match json!($($json)+) {
            Value::Object(map) => map,
            _ => unreachable!(),
        });
    };
}
table!(PROJECT, {"meter": [{"bar": 1, "start": 0.0, "numerator": 4, "denominator": 4}]});
table!(TRACK, {"bus": false, "routing": {}});
table!(ROUTING, {"output": null, "sends": [[null, 0.25], [null, 0.25]], "duck": null, "amount": 0.7, "release": 0.2});
table!(CLIP, {
    "notes": [], "muted": false, "sample": null, "offset": 0.0, "reverse": false, "repeat": false,
    "gain_db": 0.0, "semitones": 0.0, "fade_in": 0.0, "fade_out": 0.0
});
table!(LANE, {"bypass": false});
table!(EXPRESSION, {
    "bend_from": 0.0, "bend_to": 0.0, "pressure": 0.0, "timbre": 0.5, "pan": 0.0, "articulation": "normal"
});
table!(TIME, {"stretch": 1.0, "pitch": 0.0, "formant": null, "source_bpm": null, "mode": "music", "markers": []});
table!(FX, {
    "high_pass": null, "eq": [], "gate": null, "compressor": null, "echo": null, "reverb": null,
    "width": 1.0, "invert_left": false, "invert_right": false, "limiter_db": null
});
table!(BAND, {"kind": "peak", "gain_db": 0.0, "q": 0.71});
table!(GATE, {"threshold_db": -45.0, "attack_ms": 1.0, "hold_ms": 40.0, "release_ms": 120.0, "floor_db": -60.0});
table!(COMPRESSOR, {
    "threshold_db": -18.0, "ratio": 3.0, "attack_ms": 10.0, "release_ms": 120.0, "knee_db": 6.0,
    "makeup_db": 0.0, "mix": 1.0
});
table!(ECHO, {"beats": 0.75, "feedback": 0.42, "ping_pong": true, "low_cut": 20.0, "high_cut": 20000.0});
table!(REVERB, {"decay": 1.8, "predelay_ms": 12.0, "size": 0.5, "damping": 0.5, "low_cut": 120.0});
table!(SAMPLER, {
    "name": "Sampler", "zones": [], "attack": 0.002, "decay": 0.1, "sustain": 1.0, "release": 0.08,
    "one_shot": false
});
table!(ZONE, {
    "velocity_low": 0.0, "velocity_high": 1.0, "start": 0.0, "end": 0.0, "gain_db": 0.0, "pan": 0.0,
    "tune": 0.0, "looped": null
});
table!(TAKE, {"offset": 0.0, "rating": 0});
table!(REGION, {"crossfade": 0.0});
table!(CONTROL, {"glide": false});
table!(TEMPO, {"ramp": false});

fn fill(value: &mut Value, table: &Table) {
    if let Value::Object(map) = value {
        for (name, v) in table.iter() {
            if !map.contains_key(name) {
                map.insert(name.clone(), v.clone());
            }
        }
    }
}
fn fill_each(value: Option<&mut Value>, table: &Table) {
    for item in value.and_then(Value::as_array_mut).into_iter().flatten() {
        fill(item, table)
    }
}
fn fill_fx(fx: &mut Value) {
    fill(fx, &FX);
    fill_each(fx.get_mut("eq"), &BAND);
    for (name, table) in [("gate", &GATE), ("compressor", &COMPRESSOR), ("echo", &ECHO), ("reverb", &REVERB)] {
        if let Some(v) = fx.get_mut(name) {
            fill(v, table)
        }
    }
}
/// Drop members that say nothing, so equal songs have equal hashes.
fn drop_empty(map: &mut Object, names: &[&str]) {
    for name in names {
        let empty = match map.get(*name) {
            None => false,
            Some(Value::Null | Value::Bool(false)) => true,
            Some(Value::String(s)) => s.is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(Value::Number(n)) => n.as_f64() == Some(0.),
            Some(v @ Value::Object(_)) => {
                (*name == "fx" || *name == "master_fx") && v.as_object() == Some(&*FX)
                    || *name == "time" && v.as_object() == Some(&*TIME)
                    || *name == "expression" && v.as_object() == Some(&*EXPRESSION)
            }
            _ => false,
        };
        if empty {
            map.remove(*name);
        }
    }
}

/// Fill in defaults for one part of a song, given in its stored form.
pub fn complete(value: &mut Value) {
    let kind = text(value, "kind").to_owned();
    normalize("", value);
    match kind.as_str() {
        "project" => {
            fill(value, &PROJECT);
            fill_each(value.get_mut("tempo"), &TEMPO);
            if let Some(fx) = value.get_mut("master_fx") {
                fill_fx(fx)
            }
            drop_empty(value.as_object_mut().unwrap(), &["tempo", "keys", "master_fx", "grooves"]);
        }
        "track" => {
            fill(value, &TRACK);
            fill(&mut value["routing"], &ROUTING);
            if let Some(fx) = value.get_mut("fx") {
                fill_fx(fx)
            }
            if let Some(sampler) = value.get_mut("sampler") {
                fill(sampler, &SAMPLER);
                fill_each(sampler.get_mut("zones"), &ZONE);
                for zone in sampler.get_mut("zones").and_then(Value::as_array_mut).into_iter().flatten() {
                    if let Some(region) = zone.get_mut("looped") {
                        fill(region, &REGION)
                    }
                }
            }
            drop_empty(
                value.as_object_mut().unwrap(),
                &[
                    "tint",
                    "strip_color",
                    "automation",
                    "inserts",
                    "fx",
                    "sampler",
                    "frozen",
                    "disabled",
                    "folder",
                    "keyswitches",
                ],
            );
            if value.get("swing") == Some(&Value::Null) {
                value.as_object_mut().unwrap().remove("swing");
            }
        }
        "clip" => {
            fill(value, &CLIP);
            if let Some(time) = value.get_mut("time") {
                fill(time, &TIME)
            }
            if let Some(region) = value.get_mut("loop_region") {
                fill(region, &REGION)
            }
            fill_each(value.get_mut("takes"), &TAKE);
            fill_each(value.get_mut("controls"), &CONTROL);
            drop_empty(
                value.as_object_mut().unwrap(),
                &["tint", "time", "loop_region", "takes", "controls", "link", "group"],
            );
            sort_notes(value);
        }
        "lane" => {
            fill(value, &LANE);
            for point in value.get_mut("points").and_then(Value::as_array_mut).into_iter().flatten() {
                if point.get("curve").and_then(Value::as_str) == Some("linear") {
                    point.as_object_mut().unwrap().remove("curve");
                }
            }
        }
        "cue" => {
            for word in value.get_mut("words").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(word) = word.as_object_mut() {
                    // Pitch 0 is a note, so only null is empty there.
                    drop_empty(word, &["say", "joined", "stress"]);
                    if word.get("pitch") == Some(&Value::Null) {
                        word.remove("pitch");
                    }
                }
            }
            drop_empty(value.as_object_mut().unwrap(), &["words", "length", "singer"]);
        }
        _ => {}
    }
}

/// Turn notes into sorted rows. `order` remembers the order they were in.
fn sort_notes(clip: &mut Value) {
    let Some(notes) = clip.get_mut("notes").and_then(Value::as_array_mut) else { return };
    let already = notes.iter().all(Value::is_array);
    for note in notes.iter_mut() {
        if let Value::Object(map) = note {
            let mut take = |name| map.remove(name).unwrap_or(Value::Null);
            let mut row = vec![take("pitch"), take("start"), take("duration"), take("velocity")];
            if let Some(expression) = map.remove("expression") {
                row.push(expression)
            }
            *note = Value::Array(row);
        }
        if let Some(row) = note.as_array_mut()
            && row.len() > 4
        {
            fill(&mut row[4], &EXPRESSION);
            if row[4].is_null() || row[4].as_object() == Some(&*EXPRESSION) {
                row.truncate(4)
            }
        }
    }
    let place = |v: &Value| (v[1].as_f64().unwrap_or(0.), v[0].as_i64().unwrap_or(0));
    let sorted = notes.is_sorted_by(|a, b| place(a) <= place(b));
    if already && sorted {
        // A stored order stays valid while the rows are unchanged.
        let count = notes.len();
        let map = clip.as_object_mut().unwrap();
        if map.get("order").is_some_and(|o| o.as_array().is_none_or(|o| o.len() != count)) {
            map.remove("order");
        }
        return;
    }
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&a, &b| place(&notes[a]).partial_cmp(&place(&notes[b])).unwrap_or(std::cmp::Ordering::Equal));
    let rows = order.iter().map(|&i| std::mem::take(&mut notes[i])).collect();
    *notes = rows;
    let map = clip.as_object_mut().unwrap();
    map.remove("order");
    if !already && !order.is_sorted() {
        map.insert("order".into(), json!(order));
    }
}

// Recordings

/// Visit every member named `sample`, with the object that holds it.
fn each_sample(value: &mut Value, visit: &mut impl FnMut(&mut Object) -> Result<()>) -> Result<()> {
    match value {
        Value::Object(map) => {
            if map.get("sample").is_some_and(|v| !v.is_null()) {
                visit(map)?
            }
            map.values_mut().try_for_each(|v| each_sample(v, visit))
        }
        Value::Array(items) => {
            // Notes hold no recordings, and there are many of them.
            if items.first().is_some_and(Value::is_array) {
                return Ok(());
            }
            items.iter_mut().try_for_each(|v| each_sample(v, visit))
        }
        _ => Ok(()),
    }
}

/// Hashes of the recordings in a stored track or clip, in the order Vibe
/// numbers them.
pub fn sample_hashes(value: &Value) -> Vec<String> {
    let mut found = vec![];
    let mut add = |v: &Value| found.extend(v.get("sample").and_then(Value::as_str).map(String::from));
    add(value);
    list(value, "takes").iter().for_each(&mut add);
    value.get("sampler").map_or(&[][..], |s| list(s, "zones")).iter().for_each(&mut add);
    value.get("frozen").into_iter().for_each(&mut add);
    found
}

// Files

fn assign_ids(project: &mut Value, bytes: &[u8]) {
    fn assign(value: &mut Value, seen: &mut HashSet<String>, bytes: &[u8], seed: &mut Option<Vec<u8>>, path: String) {
        let id = text(value, "id").to_ascii_lowercase();
        if json::is_hex(&id, 16) && id != "0000000000000000" && seen.insert(id.clone()) {
            value["id"] = id.into();
            return;
        }
        let seed = seed.get_or_insert_with(|| Sha256::digest(bytes).to_vec());
        for nonce in 0u64.. {
            let hash = Sha256::new().chain_update(&seed).chain_update(format!("{path}/{nonce}")).finalize();
            let id = json::hex(&hash[..8]);
            if id != "0000000000000000" && seen.insert(id.clone()) {
                value["id"] = id.into();
                return;
            }
        }
    }
    let (seen, seed) = (&mut HashSet::new(), &mut None);
    for (i, track) in items(project, "tracks").enumerate() {
        assign(track, seen, bytes, seed, format!("track/{i}"));
        for (names, kind) in [("clips", "clip"), ("automation", "lane"), ("inserts", "insert")] {
            for (j, item) in items(track, names).enumerate() {
                assign(item, seen, bytes, seed, format!("track/{i}/{kind}/{j}"))
            }
        }
    }
    for (i, cue) in items(project, "cues").enumerate() {
        assign(cue, seen, bytes, seed, format!("cue/{i}"))
    }
}
fn items<'a>(value: &'a mut Value, name: &str) -> impl Iterator<Item = &'a mut Value> {
    value.get_mut(name).and_then(Value::as_array_mut).into_iter().flatten()
}

/// Read a `.vibe` file into the store's memory and return the hash of its
/// song. `previous` supplies vendor members, which the file cannot hold.
pub fn import(store: &Store, bytes: &[u8], previous: Option<&str>) -> Result<String> {
    need!(bytes.len() as u64 <= crate::store::LIMIT, Invalid, "The song file is larger than 256 MiB");
    let document: Document = match serde_json::from_slice(bytes) {
        Ok(d) => d,
        Err(e) => fail!(Invalid, "Not a .vibe song: {e}"),
    };
    need!(document.format == "vibe-project", Invalid, "Not a .vibe song");
    need!(document.version != 1, Invalid, "This is an old web song. Open it in Vibe and save it first.");
    need!(
        (PLAIN_FILE..=MODERN_FILE).contains(&document.version),
        Invalid,
        "Unsupported .vibe version {}",
        document.version
    );
    let mut project = document.project;
    need!(project.is_object(), Invalid, "The song has no project");
    for name in ["tracks", "cues"] {
        need!(
            project.get(name).and_then(Value::as_array).is_some_and(|a| a.iter().all(Value::is_object)),
            Invalid,
            "The song has no list of {name}"
        );
    }
    for (track, ids) in items(&mut project, "tracks").zip(document.insert_ids) {
        for (slot, id) in items(track, "inserts").zip(ids) {
            if let Some(slot) = slot.as_object_mut() {
                slot.insert("id".into(), id.into());
            }
        }
    }
    assign_ids(&mut project, bytes);

    // Number recordings by first use and drop unused ones.
    let known = previous.and_then(|p| store.part(p, "project").ok());
    let known: Vec<&str> = known.iter().flat_map(|p| strings(p, "samples")).collect();
    let pool = document
        .samples
        .par_iter()
        .enumerate()
        .map(|(i, raw)| {
            let raw = raw.get().trim();
            let body = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).context("Invalid recording")?;
            let data = if body.contains('\\') {
                STANDARD.decode(serde_json::from_str::<String>(raw)?)
            } else {
                STANDARD.decode(body)
            };
            let data = data.context("Invalid recording")?;
            need!(!data.is_empty(), Invalid, "The song has an empty recording");
            // Most recordings are the ones from last time. Comparing them with
            // the stored file is much faster than hashing them again.
            match known.get(i).filter(|hash| store.audio_is(hash, &data)) {
                Some(hash) => Ok(hash.to_string()),
                None => Ok(store.put_audio(data)),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut used: Vec<usize> = vec![];
    let mut samples: Vec<String> = vec![];
    for track in items(&mut project, "tracks") {
        let mut link = |map: &mut Object| {
            let index = map["sample"].as_u64().map(|i| i as usize).filter(|i| *i < pool.len());
            let Some(index) = index else { fail!(Invalid, "The song uses a missing recording") };
            let place = used.iter().position(|i| *i == index).unwrap_or_else(|| {
                used.push(index);
                samples.push(pool[index].clone());
                used.len() - 1
            });
            map.insert("sample".into(), pool[index].clone().into());
            if samples.iter().position(|h| *h == pool[index]) != Some(place) {
                map.insert("sample_index".into(), place.into());
            }
            Ok(())
        };
        for clip in items(track, "clips") {
            // The clip's own recording comes before its takes.
            each_sample(clip, &mut link)?
        }
        for name in ["sampler", "frozen"] {
            if let Some(v) = track.get_mut(name) {
                each_sample(v, &mut link)?
            }
        }
    }
    project["samples"] = json!(samples);
    let root = split(store, project)?;
    let root = match previous {
        Some(previous) if previous != root => carry(store, previous, &root)?,
        _ => root,
    };
    validate(store, &root)?;
    Ok(root)
}

/// Store a nested song as separate objects.
pub fn split(store: &Store, mut project: Value) -> Result<String> {
    let part = |mut value: Value, kind: &str| {
        value["kind"] = kind.into();
        complete(&mut value);
        crate::schema::validate(crate::schema::Schema::Object, &value, &label(&value))?;
        Ok(Value::from(store.put(value)))
    };
    for track in items(&mut project, "tracks") {
        for (name, kind) in [("clips", "clip"), ("automation", "lane")] {
            if let Some(Value::Array(all)) = track.get_mut(name) {
                *all = std::mem::take(all).into_par_iter().map(|v| part(v, kind)).collect::<Result<_>>()?
            }
        }
        *track = part(track.take(), "track")?;
    }
    for cue in items(&mut project, "cues") {
        *cue = part(cue.take(), "cue")?
    }
    match part(project, "project")? {
        Value::String(root) => Ok(root),
        _ => unreachable!(),
    }
}
fn label(value: &Value) -> String {
    match text(value, "name") {
        "" => text(value, "kind").to_owned(),
        name => format!("{} {name:?}", text(value, "kind")),
    }
}

fn vendor(value: &Value) -> Vec<(&String, &Value)> {
    value.as_object().into_iter().flatten().filter(|(k, _)| k.starts_with("x-")).collect()
}

/// Copy vendor members from an earlier song to the same items in a new one.
fn carry(store: &Store, previous: &str, root: &str) -> Result<String> {
    let (old, new) = (store.part(previous, "project")?, store.part(root, "project")?);
    store.warm(strings(&old, "tracks"))?;
    // Unchanged parts already have theirs, so read only parts that differ.
    let differing = |old: &Value, new: &Value, name: &str| -> Result<HashMap<String, Arc<Value>>> {
        let known: HashSet<_> = strings(new, name).collect();
        let hashes: Vec<_> = strings(old, name).filter(|h| !known.contains(h)).collect();
        store.warm(hashes.iter().copied())?;
        hashes
            .into_iter()
            .map(|h| store.get(h))
            .filter(|v| v.as_ref().map_or(true, |v| name == "tracks" || !vendor(v).is_empty()))
            .map(|v| v.map(|v| (text(&v, "id").to_owned(), v)))
            .collect()
    };
    let restore = |hash: &Value, old: &HashMap<String, Arc<Value>>| -> Result<Value> {
        let value = store.get(hash.as_str().unwrap_or_default())?;
        let Some(before) = old.get(text(&value, "id")) else { return Ok(hash.clone()) };
        let members = vendor(before);
        if members.is_empty() {
            return Ok(hash.clone());
        }
        let mut value = (*value).clone();
        for (k, v) in members {
            value[k.as_str()] = v.clone()
        }
        Ok(store.put(value).into())
    };
    let mut project = (*new).clone();
    for (k, v) in vendor(&old) {
        project[k.as_str()] = v.clone()
    }
    let cues = differing(&old, &new, "cues")?;
    if !cues.is_empty() {
        for cue in items(&mut project, "cues") {
            *cue = restore(cue, &cues)?
        }
    }
    let tracks = differing(&old, &new, "tracks")?;
    let mut clips = HashMap::new();
    let mut lanes = HashMap::new();
    for before in tracks.values() {
        // Compare with every clip, because a clip may have moved to another track.
        clips.extend(differing(before, &json!({}), "clips")?);
        lanes.extend(differing(before, &json!({}), "automation")?);
    }
    if !tracks.is_empty() {
        for track in items(&mut project, "tracks") {
            let mut value = (*store.get(track.as_str().unwrap_or_default())?).clone();
            for (name, old) in [("clips", &clips), ("automation", &lanes)] {
                if !old.is_empty() {
                    for item in items(&mut value, name) {
                        *item = restore(item, old)?
                    }
                }
            }
            if let Some(before) = tracks.get(text(&value, "id")) {
                for (k, v) in vendor(before) {
                    value[k.as_str()] = v.clone()
                }
            }
            *track = store.put(value).into();
        }
    }
    Ok(store.put(project))
}

/// A checkpoint's song as one nested value.
pub fn nested(store: &Store, root: &str) -> Result<Value> {
    let mut song = (*store.part(root, "project")?).clone();
    preload(store, root)?;
    let open = |hash: &Value, kind| store.part(hash.as_str().unwrap_or_default(), kind).map(|v| (*v).clone());
    for cue in items(&mut song, "cues") {
        *cue = open(cue, "cue")?
    }
    for track in items(&mut song, "tracks") {
        *track = open(track, "track")?;
        for clip in items(track, "clips") {
            *clip = open(clip, "clip")?
        }
        if track.get("automation").is_none() {
            track["automation"] = json!([])
        }
        for lane in items(track, "automation") {
            *lane = open(lane, "lane")?
        }
    }
    Ok(song)
}

/// Read a whole song into memory in parallel.
pub fn preload(store: &Store, root: &str) -> Result<()> {
    let project = store.part(root, "project")?;
    store.warm(strings(&project, "tracks").chain(strings(&project, "cues")))?;
    let tracks = strings(&project, "tracks").map(|h| store.part(h, "track")).collect::<Result<Vec<_>>>()?;
    store.warm(tracks.iter().flat_map(|t| strings(t, "clips").chain(strings(t, "automation"))))
}

/// The bytes of a `.vibe` file for a stored song.
pub fn export(store: &Store, root: &str) -> Result<Vec<u8>> {
    let mut song = nested(store, root)?;
    let samples: Vec<String> = strings(&song, "samples").map(String::from).collect();
    fn plain(value: &mut Value) {
        if let Value::Object(map) = value {
            map.remove("kind");
            map.retain(|k, _| !k.starts_with("x-"));
        }
    }
    let mut version = if modern_song(&song) { MODERN_FILE } else { PLAIN_FILE };
    if version == PLAIN_FILE && song.get("meter").is_some_and(|m| Some(m) != PROJECT.get("meter")) {
        version = EXTENDED_FILE
    }
    let mut insert_ids = vec![];
    for track in items(&mut song, "tracks") {
        if version == PLAIN_FILE && (!list(track, "automation").is_empty() || !list(track, "inserts").is_empty()) {
            version = EXTENDED_FILE
        }
        let mut ids = vec![];
        for slot in items(track, "inserts") {
            ids.extend(slot.as_object_mut().and_then(|s| s.remove("id")));
        }
        insert_ids.push(ids);
        each_sample(track, &mut |map| {
            let hash = map["sample"].as_str().unwrap_or_default();
            let index = match map.get("sample_index").and_then(Value::as_u64) {
                Some(i) => Some(i as usize),
                None => samples.iter().position(|s| s == hash),
            };
            let index = index.filter(|i| samples.get(*i).is_some_and(|s| s == hash));
            let Some(index) = index else { fail!(Invalid, "The song uses an unlisted recording") };
            map.remove("sample_index");
            map.insert("sample".into(), index.into());
            Ok(())
        })?;
        for clip in items(track, "clips") {
            let order: Option<Vec<usize>> =
                clip.as_object_mut().and_then(|c| c.remove("order")).and_then(|o| serde_json::from_value(o).ok());
            let Some(Value::Array(notes)) = clip.get_mut("notes") else { continue };
            for note in notes.iter_mut() {
                let Value::Array(row) = note.take() else { continue };
                let names = ["pitch", "start", "duration", "velocity", "expression"];
                *note = names.into_iter().map(String::from).zip(row).collect::<Object>().into();
            }
            if let Some(order) = order {
                need!(is_permutation(&order, notes.len()), Invalid, "Invalid note order");
                let mut original = vec![Value::Null; notes.len()];
                for (note, i) in notes.iter_mut().zip(order) {
                    original[i] = note.take()
                }
                *notes = original;
            }
            plain(clip);
        }
        items(track, "automation").for_each(plain);
        if list(track, "automation").is_empty() {
            track.as_object_mut().unwrap().remove("automation");
        }
        plain(track);
    }
    items(&mut song, "cues").for_each(plain);
    plain(&mut song);
    song.as_object_mut().unwrap().remove("samples");
    let audio = samples.par_iter().map(|h| Ok(STANDARD.encode(store.audio(h)?))).collect::<Result<Vec<_>>>()?;
    let mut file = Vec::with_capacity(audio.iter().map(|a| a.len() + 3).sum::<usize>() + 256 * 1024);
    file.extend(format!("{{\"format\":\"vibe-project\",\"version\":{version},\"project\":").bytes());
    serde_json::to_writer(&mut file, &song)?;
    if insert_ids.iter().any(|ids| !ids.is_empty()) {
        file.extend(b",\"insert_ids\":");
        serde_json::to_writer(&mut file, &insert_ids)?;
    }
    file.extend(b",\"samples\":[");
    for (i, text) in audio.iter().enumerate() {
        file.extend(if i > 0 { ",\"" } else { "\"" }.bytes());
        file.extend(text.bytes());
        file.push(b'"');
    }
    file.extend(b"]}");
    Ok(file)
}

fn is_permutation(order: &[usize], count: usize) -> bool {
    let mut seen = vec![false; count];
    order.len() == count && order.iter().all(|&i| i < count && !std::mem::replace(&mut seen[i], true))
}

/// Whether older versions of Vibe would lose something, which decides the
/// version number of the file.
fn modern_song(song: &Value) -> bool {
    const TRACK: [&str; 7] = ["fx", "sampler", "frozen", "disabled", "swing", "folder", "keyswitches"];
    const CLIP: [&str; 6] = ["time", "loop_region", "takes", "controls", "link", "group"];
    const BASIC: [&str; 6] = ["volume", "pan", "cutoff", "drive", "delay", "space"];
    let has = |v: &Value, names: &[&str]| names.iter().any(|n| v.get(*n).is_some());
    has(song, &["tempo", "keys", "grooves", "master_fx"])
        || list(song, "cues").iter().any(|c| has(c, &["words", "length", "singer"]))
        || list(song, "tracks").iter().any(|t| {
            has(t, &TRACK)
                || list(t, "automation").iter().any(|l| {
                    !BASIC.contains(&text(l, "target")) || list(l, "points").iter().any(|p| p.get("curve").is_some())
                })
                || list(t, "clips").iter().any(|c| {
                    has(c, &CLIP) || list(c, "notes").iter().any(|n| n.as_array().is_some_and(|n| n.len() > 4))
                })
        })
}

// Rules for a whole song

fn within(value: &Value, name: &str, range: RangeInclusive<f64>, place: &str) -> Result<()> {
    if let Some(v) = value.get(name).and_then(Value::as_f64) {
        need!(range.contains(&v), Invalid, "{place}: {name} {v} is outside {} to {}", range.start(), range.end());
    }
    Ok(())
}
fn short(value: &Value, name: &str, limit: usize, place: &str) -> Result<()> {
    need!(text(value, name).len() <= limit, Invalid, "{place}: {name} is longer than {limit} bytes");
    Ok(())
}
fn rising(items: &[Value], name: &str) -> bool {
    items.windows(2).all(|w| number(&w[0], name) < number(&w[1], name))
}

/// The range of an automation target.
pub fn target_range(target: &Value) -> RangeInclusive<f64> {
    match target.as_str() {
        Some("volume") => -60.0..=12.0,
        Some("pan") => -1.0..=1.0,
        Some("cutoff") => 40.0..=20_000.0,
        Some("high_pass") => 20.0..=20_000.0,
        Some("width") => 0.0..=2.0,
        Some("echo_feedback") => 0.0..=0.95,
        Some("reverb_decay") => 0.1..=20.0,
        Some("comp_threshold") => -80.0..=0.0,
        None if target.get("eq_gain").is_some() => -24.0..=24.0,
        _ => 0.0..=1.0,
    }
}

fn check_fx(fx: &Value, place: &str) -> Result<()> {
    let hz = 20.0..=20_000.0;
    let level = -80.0..=0.0;
    within(fx, "high_pass", hz.clone(), place)?;
    within(fx, "width", 0.0..=2.0, place)?;
    within(fx, "limiter_db", -24.0..=0.0, place)?;
    need!(list(fx, "eq").len() <= 8, Invalid, "{place}: an EQ holds up to 8 bands");
    for band in list(fx, "eq") {
        within(band, "freq", hz.clone(), place)?;
        within(band, "gain_db", -24.0..=24.0, place)?;
        within(band, "q", 0.1..=18.0, place)?;
    }
    if let Some(c) = fx.get("compressor") {
        within(c, "threshold_db", level.clone(), place)?;
        within(c, "ratio", 1.0..=50.0, place)?;
        within(c, "attack_ms", 0.05..=500.0, place)?;
        within(c, "release_ms", 1.0..=5000.0, place)?;
        within(c, "knee_db", 0.0..=24.0, place)?;
        within(c, "makeup_db", -24.0..=24.0, place)?;
        within(c, "mix", 0.0..=1.0, place)?;
    }
    if let Some(g) = fx.get("gate") {
        within(g, "threshold_db", level.clone(), place)?;
        within(g, "floor_db", level, place)?;
        within(g, "attack_ms", 0.05..=500.0, place)?;
        within(g, "hold_ms", 0.0..=2000.0, place)?;
        within(g, "release_ms", 1.0..=5000.0, place)?;
    }
    if let Some(e) = fx.get("echo") {
        within(e, "beats", 0.03125..=8.0, place)?;
        within(e, "feedback", 0.0..=0.95, place)?;
        within(e, "low_cut", hz.clone(), place)?;
        within(e, "high_cut", hz.clone(), place)?;
    }
    if let Some(r) = fx.get("reverb") {
        within(r, "decay", 0.1..=20.0, place)?;
        within(r, "predelay_ms", 0.0..=250.0, place)?;
        within(r, "size", 0.0..=1.0, place)?;
        within(r, "damping", 0.0..=1.0, place)?;
        within(r, "low_cut", hz, place)?;
    }
    Ok(())
}

fn check_clip(clip: &Value, sound: &str, samples: &HashSet<&str>) -> Result<()> {
    let place = format!("Clip {:?}", text(clip, "name"));
    short(clip, "name", 256, &place)?;
    let length = number(clip, "length");
    need!(
        number(clip, "start") >= 0. && length >= 0.01 && number(clip, "start") + length <= BEATS,
        Invalid,
        "{place} must lie between beats 0 and {BEATS}"
    );
    within(clip, "gain_db", -60.0..=12.0, &place)?;
    within(clip, "semitones", -36.0..=36.0, &place)?;
    for name in ["offset", "fade_in", "fade_out"] {
        within(clip, name, 0.0..=8192.0, &place)?
    }
    let recorded = clip.get("sample").is_some_and(Value::is_string);
    need!(
        recorded == (sound == "audio"),
        Invalid,
        "{place}: audio tracks hold recordings, and other tracks hold notes"
    );
    let notes = list(clip, "notes");
    need!(!recorded || notes.is_empty(), Invalid, "{place}: a recording cannot hold notes");
    if let Some(order) = clip.get("order") {
        let order: Vec<usize> = serde_json::from_value(order.clone())?;
        need!(is_permutation(&order, notes.len()), Invalid, "{place}: invalid note order")
    }
    let mut last = (-1., 0);
    for note in notes {
        let at = (note[1].as_f64().unwrap_or(-1.), note[0].as_u64().unwrap_or(0));
        need!(last <= at, Invalid, "{place}: notes are not sorted");
        last = at;
        need!(
            at.0 < length && (0.001..=BEATS).contains(&note[2].as_f64().unwrap_or(0.)),
            Invalid,
            "{place}: the note {} at beat {} must start inside the clip and last 0.001 beats or more",
            crate::keys::pitch_name(at.1),
            at.0
        );
        if let Some(e) = note.get(4) {
            within(e, "bend_from", -48.0..=48.0, &place)?;
            within(e, "bend_to", -48.0..=48.0, &place)?;
            within(e, "pressure", 0.0..=1.0, &place)?;
            within(e, "timbre", 0.0..=1.0, &place)?;
            within(e, "pan", -1.0..=1.0, &place)?;
        }
    }
    if let Some(t) = clip.get("time") {
        within(t, "stretch", 0.125..=8.0, &place)?;
        within(t, "pitch", -36.0..=36.0, &place)?;
        within(t, "formant", -24.0..=24.0, &place)?;
        within(t, "source_bpm", 20.0..=400.0, &place)?;
        let markers = list(t, "markers");
        need!(
            markers.len() <= 1024 && markers.len() != 1 && rising(markers, "source") && rising(markers, "beat"),
            Invalid,
            "{place}: warp markers need at least two points in increasing order"
        );
    }
    if let Some(r) = clip.get("loop_region") {
        check_region(r, &place)?
    }
    let controls = list(clip, "controls");
    need!(controls.len() <= 16_384, Invalid, "{place}: too many performance controls");
    for c in controls {
        within(c, "beat", 0.0..=BEATS, &place)?;
        let bend = c["control"] == "pitch_bend";
        within(c, "value", if bend { -48.0..=48.0 } else { 0.0..=1.0 }, &place)?;
    }
    for hash in sample_hashes(clip) {
        need!(samples.contains(&*hash), Invalid, "{place} uses an unlisted recording")
    }
    Ok(())
}
fn check_region(r: &Value, place: &str) -> Result<()> {
    let (start, end, fade) = (number(r, "start"), number(r, "end"), number(r, "crossfade"));
    // Allow for rounding, because these are singles.
    need!(
        start >= 0. && end >= start + 0.000_999 && end <= 8192. && fade >= 0. && fade <= (end - start) / 2. + 1e-4,
        Invalid,
        "{place}: invalid loop region"
    );
    Ok(())
}

/// Check every rule that Vibe applies when it opens a song.
pub fn validate(store: &Store, root: &str) -> Result<()> {
    preload(store, root)?;
    let project = store.part(root, "project")?;
    let p = &*project;
    let samples: HashSet<&str> = strings(p, "samples").collect();
    short(p, "name", 256, "Song")?;
    short(p, "key", 64, "Song")?;
    within(p, "bpm", 30.0..=300.0, "Song")?;
    within(p, "swing", 0.0..=1.0, "Song")?;
    within(p, "master_db", -60.0..=12.0, "Song")?;
    need!(
        number(p, "loop_end") >= number(p, "loop_start") + 0.25 && number(p, "loop_end") <= BEATS,
        Invalid,
        "Song: the loop must be at least a quarter of a beat and end by beat {BEATS}"
    );
    let (tempo, keys) = (list(p, "tempo"), list(p, "keys"));
    need!(tempo.len() <= 512 && rising(tempo, "beat"), Invalid, "Song: tempo changes must be in order");
    need!(keys.len() <= 256 && rising(keys, "beat"), Invalid, "Song: key changes must be in order");
    for t in tempo {
        within(t, "bpm", 30.0..=300.0, "Tempo change")?;
        within(t, "beat", 0.0..=BEATS, "Tempo change")?;
    }
    for k in keys {
        short(k, "key", 64, "Key change")?;
        within(k, "beat", 0.0..=BEATS, "Key change")?;
    }
    check_meter(list(p, "meter"))?;
    if let Some(fx) = p.get("master_fx") {
        check_fx(fx, "Master")?
    }
    need!(list(p, "grooves").len() <= 64, Invalid, "Song: too many grooves");

    let mut ids = HashSet::new();
    let mut unique = |value: &Value| {
        let id = text(value, "id");
        need!(ids.insert(id.to_owned()), Invalid, "Two items share the ID {id}");
        Ok(())
    };
    need!(list(p, "cues").len() <= 4096, Invalid, "Song: more than 4096 cues");
    for hash in strings(p, "cues") {
        let cue = store.part(hash, "cue")?;
        unique(&cue)?;
        short(&cue, "text", 4096, "Cue")?;
        short(&cue, "singer", 256, "Cue")?;
        within(&cue, "start", 0.0..=BEATS, "Cue")?;
        within(&cue, "length", 0.0..=BEATS, "Cue")?;
        let words = list(&cue, "words");
        need!(
            words.len() <= 512 && words.windows(2).all(|w| number(&w[0], "start") <= number(&w[1], "start")),
            Invalid,
            "Cue {:?}: words must be in order",
            text(&cue, "text")
        );
    }

    let tracks = strings(p, "tracks").map(|h| store.part(h, "track")).collect::<Result<Vec<_>>>()?;
    need!(tracks.len() <= TRACKS, Invalid, "A song holds up to {TRACKS} tracks, and this one has {}", tracks.len());
    let (mut clips, mut notes) = (0, 0);
    for track in &tracks {
        let t = &**track;
        let place = format!("Track {:?}", text(t, "name"));
        unique(t)?;
        list(t, "inserts").iter().try_for_each(&mut unique)?;
        short(t, "name", 256, &place)?;
        short(t, "folder", 256, &place)?;
        within(t, "volume_db", -60.0..=12.0, &place)?;
        within(t, "cutoff", 40.0..=20_000.0, &place)?;
        within(t, "swing", 0.0..=1.0, &place)?;
        need!(list(t, "inserts").len() <= 8, Invalid, "{place} holds more than 8 plug-ins");
        if let Some(fx) = t.get("fx") {
            check_fx(fx, &place)?
        }
        let sound = text(t, "sound");
        need!(t.get("sampler").is_none() || sound != "audio", Invalid, "{place}: an instrument needs a MIDI track");
        for zone in t.get("sampler").map_or(&[][..], |s| list(s, "zones")) {
            if let Some(region) = zone.get("looped").filter(|r| r.is_object()) {
                check_region(region, &place)?
            }
        }
        for hash in sample_hashes(t) {
            need!(samples.contains(&*hash), Invalid, "{place} uses an unlisted recording")
        }
        let mut targets = HashSet::new();
        for hash in strings(t, "automation") {
            let lane = store.part(hash, "lane")?;
            unique(&lane)?;
            let target = &lane["target"];
            need!(targets.insert(target.to_string()), Invalid, "{place} has two lanes for {target}");
            let points = list(&lane, "points");
            need!(
                (1..=4096).contains(&points.len()) && rising(points, "beat"),
                Invalid,
                "{place}: automation needs 1 to 4096 points in order"
            );
            for point in points {
                within(point, "beat", 0.0..=BEATS, &place)?;
                within(point, "value", target_range(target), &place)?;
            }
        }
        for hash in strings(t, "clips") {
            let clip = store.part(hash, "clip")?;
            unique(&clip)?;
            check_clip(&clip, sound, &samples)?;
            clips += 1;
            notes += list(&clip, "notes").len();
        }
    }
    need!(clips <= 4096 && notes <= 100_000, Invalid, "A song holds up to 4096 clips and 100,000 notes");
    check_routing(&tracks)
}

fn check_meter(meter: &[Value]) -> Result<()> {
    let mut last: Option<&Value> = None;
    for m in meter {
        let bar = m["bar"].as_u64().unwrap_or(0);
        let expected = match last {
            None => {
                need!(bar == 1, Invalid, "The first time signature must start at bar 1");
                0.
            }
            Some(l) => {
                let from = l["bar"].as_u64().unwrap_or(0);
                need!(bar > from, Invalid, "Time signatures must be in order");
                number(l, "start") + (bar - from) as f64 * number(l, "numerator") * 4. / number(l, "denominator")
            }
        };
        need!(
            (number(m, "start") - expected).abs() < 1e-3 && number(m, "start") < BEATS,
            Invalid,
            "A time signature must start on a bar line. Bar {bar} starts at beat {expected}."
        );
        need!(
            number(m, "numerator") <= 32. && [1., 2., 4., 8., 16.].contains(&number(m, "denominator")),
            Invalid,
            "Unsupported time signature {}/{}",
            m["numerator"],
            m["denominator"]
        );
        last = Some(m);
    }
    Ok(())
}

/// Buses must exist and must not feed back into themselves.
fn check_routing(tracks: &[Arc<Value>]) -> Result<()> {
    // What must be rendered before each track.
    let mut needs = vec![HashSet::new(); tracks.len()];
    for (i, track) in tracks.iter().enumerate() {
        let place = format!("Track {:?}", text(track, "name"));
        let bus = track.get("bus") == Some(&Value::Bool(true));
        need!(!bus || list(track, "clips").is_empty(), Invalid, "{place}: a bus holds no clips");
        let Some(routing) = track.get("routing") else { continue };
        within(routing, "amount", 0.0..=1.0, &place)?;
        within(routing, "release", 0.01..=5.0, &place)?;
        let sends = list(routing, "sends");
        for send in sends {
            let gain = send[1].as_f64().unwrap_or(0.);
            need!((0.0..=1.).contains(&gain), Invalid, "{place}: a send level is outside 0 to 1");
        }
        for target in sends.iter().filter_map(|s| s.get(0)).chain(routing.get("output")) {
            let Some(j) = target.as_u64().map(|j| j as usize) else { continue };
            need!(
                tracks.get(j).is_some_and(|t| t.get("bus") == Some(&Value::Bool(true))),
                Invalid,
                "{place} is routed to a track that is not a bus"
            );
            needs[j].insert(i);
        }
        if let Some(j) = routing.get("duck").and_then(Value::as_u64).map(|j| j as usize) {
            need!(j < tracks.len(), Invalid, "{place} ducks to a missing track");
            needs[i].insert(j);
        }
    }
    let mut done = HashSet::new();
    while done.len() < tracks.len() {
        let next = (0..tracks.len()).find(|i| !done.contains(i) && needs[*i].is_subset(&done));
        match next {
            Some(i) => done.insert(i),
            None => fail!(Invalid, "The routing feeds back into itself"),
        };
    }
    Ok(())
}
