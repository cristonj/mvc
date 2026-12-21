//! Full validation of a store or a log.
use crate::{
    disk,
    error::{fail, need},
    json::{self, list, number, strings, text},
    log,
    store::{self, Store},
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
};

/// Validate a store folder or a log file and count what it holds.
pub fn check(path: &Path) -> Result<Value> {
    if path.is_dir() {
        return check_store(&Store::open(path)?);
    }
    match disk::read_optional(path)? {
        Some(data) => log::check(&json::parse(&data)?),
        None => fail!(NotFound, "{} does not exist", path.display()),
    }
}

/// Read every object and recording that a name reaches, and check each rule of
/// sections 3 to 7.
pub fn check_store(store: &Store) -> Result<Value> {
    let refs = store.refs()?;
    let checkpoints = store.walk(store::tips(&refs))?;
    let roots: BTreeSet<&str> = checkpoints.values().map(|c| text(c, "root")).collect();
    let paths = store.reachable(checkpoints.keys())?;
    let mut hashes = (vec![], vec![]);
    for path in &paths {
        let parts: Vec<_> = path.iter().map(|p| p.to_string_lossy()).collect();
        let name = format!("{}{}", parts[1], parts[2].split('.').next().unwrap_or_default());
        if parts[0] == "audio" { hashes.1.push(name) } else { hashes.0.push(name) }
    }
    // Read the files again: a walk may have used the cache of checkpoints.
    let loose = hashes
        .0
        .par_iter()
        .map(|h| {
            let data = store.object_bytes(h)?;
            Ok(usize::from(json::canonical(&json::parse(&data)?) != data))
        })
        .sum::<Result<usize>>()?;
    hashes.1.par_iter().try_for_each(|h| store.audio(h).map(drop))?;
    roots.into_iter().try_for_each(|root| check_song(store, root))?;
    Ok(json!({
        "kind": "store",
        "checkpoints": checkpoints.len(),
        "versions": store::versions(&refs).count(),
        "tags": store::names(&refs, "tag/").filter(|(k, _)| !k.contains('/')).count(),
        "objects": hashes.0.len(),
        "recordings": hashes.1.len(),
        "noncanonical_objects": loose,
    }))
}

/// The rules of section 6. An application's own limits are not part of them.
fn check_song(store: &Store, root: &str) -> Result<()> {
    let project = store.part(root, "project")?;
    let samples: Vec<&str> = strings(&project, "samples").collect();
    let count = list(&project, "tracks").len() as u64;
    let mut ids = HashSet::new();
    let mut unique = |value: &Value| {
        need!(ids.insert(text(value, "id").to_owned()), Invalid, "Repeated ID {} in song {root}", text(value, "id"));
        Ok(())
    };
    for hash in strings(&project, "cues") {
        unique(&*store.part(hash, "cue")?)?
    }
    for hash in strings(&project, "tracks") {
        let track = store.part(hash, "track")?;
        unique(&track)?;
        list(&track, "inserts").iter().try_for_each(&mut unique)?;
        check_samples(&track, &samples)?;
        if let Some(r) = track.get("routing") {
            let targets = list(r, "sends").iter().filter_map(|s| s.get(0)).chain(r.get("output")).chain(r.get("duck"));
            need!(
                targets.filter_map(Value::as_u64).all(|i| i < count),
                Invalid,
                "Routing to a missing track in {hash}"
            );
        }
        for hash in strings(&track, "clips") {
            let clip = store.part(hash, "clip")?;
            unique(&clip)?;
            check_samples(&clip, &samples)?;
            need!(
                clip.get("sample").is_none_or(Value::is_null) || text(&track, "sound") == "audio",
                Invalid,
                "Recording on an instrument track in {hash}"
            );
            let notes = list(&clip, "notes");
            let at = |v: &Value| (v[1].as_f64().unwrap_or(0.), v[0].as_u64().unwrap_or(0));
            need!(notes.is_sorted_by(|a, b| at(a) <= at(b)), Invalid, "Unsorted notes in {hash}");
            if let Some(order) = clip.get("order").and_then(Value::as_array) {
                let rows: BTreeSet<_> = order.iter().filter_map(Value::as_u64).collect();
                need!(
                    order.len() == notes.len() && rows.into_iter().eq(0..notes.len() as u64),
                    Invalid,
                    "Invalid note order in {hash}"
                )
            }
        }
        for hash in strings(&track, "automation") {
            let lane = store.part(hash, "lane")?;
            unique(&lane)?;
            need!(
                list(&lane, "points").windows(2).all(|w| number(&w[0], "beat") < number(&w[1], "beat")),
                Invalid,
                "Unsorted points in {hash}"
            );
        }
    }
    Ok(())
}

fn check_samples(value: &Value, samples: &[&str]) -> Result<()> {
    match value {
        Value::Object(map) => {
            if let Some(used) = map.get("sample").filter(|v| !v.is_null()) {
                let first = samples.iter().position(|s| Some(*s) == used.as_str());
                let Some(first) = first else { fail!(Invalid, "Unlisted recording {used}") };
                let index = map.get("sample_index").map_or(Some(first), |i| i.as_u64().map(|i| i as usize));
                need!(
                    index.and_then(|i| samples.get(i)).copied() == used.as_str(),
                    Invalid,
                    "sample_index selects another recording"
                );
            }
            map.values().try_for_each(|v| check_samples(v, samples))
        }
        Value::Array(items) if !items.first().is_some_and(Value::is_array) => {
            items.iter().try_for_each(|v| check_samples(v, samples))
        }
        _ => Ok(()),
    }
}
