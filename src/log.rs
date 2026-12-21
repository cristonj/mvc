//! The portable log of section 8.
use crate::{
    error::need,
    json::{list, strings, text},
    keys::Tracks,
    schema::{self, Schema},
    store::{self, Store},
};
use anyhow::Result;
use rayon::prelude::*;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

/// Derive the log of a store.
pub fn derive(store: &Store) -> Result<Value> {
    let refs = store.refs()?;
    let (versions, tags): (Vec<_>, Vec<_>) =
        (store::versions(&refs).collect(), store::names(&refs, "tag/").filter(|(k, _)| !k.contains('/')).collect());
    let found = store.walk(versions.iter().chain(&tags).map(|(_, v)| *v))?;
    let mut order: Vec<(&String, &Arc<Value>)> = found.iter().collect();
    order.sort_by(|a, b| (text(b.1, "time"), b.0).cmp(&(text(a.1, "time"), a.0)));
    let rows = order.into_par_iter().map(|(id, node)| row(store, &found, id, node)).collect::<Result<Vec<_>>>()?;
    let object = |all: Vec<(&str, &str)>| all.into_iter().map(|(k, v)| (k.to_owned(), v.into())).collect::<Map<_, _>>();
    Ok(json!({
        "format": "vibe-version-log",
        "version": 1,
        "current": refs["HEAD"],
        "branches": object(versions),
        "tags": object(tags),
        "checkpoints": rows,
    }))
}

/// A log as JSON for people, with members in the order of the specification.
pub fn pretty(log: &Value) -> Result<String> {
    /// Members of one level, and what the items of its lists look like.
    struct Level(&'static [&'static str], Option<&'static Level>);
    static TRACK: Level = Level(&["id", "op", "keys"], None);
    static ROW: Level = Level(&["id", "parents", "time", "author", "song_keys", "tracks"], Some(&TRACK));
    static LOG: Level = Level(&["format", "version", "current", "branches", "tags", "checkpoints"], Some(&ROW));
    struct Ordered<'a>(&'a Value, Option<&'static Level>);
    impl Serialize for Ordered<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            match (self.0, self.1) {
                (Value::Object(map), Some(level)) => {
                    let known = level.0.iter().filter_map(|k| map.get_key_value(*k));
                    let other = map.iter().filter(|(k, _)| !level.0.contains(&k.as_str()));
                    s.collect_map(known.chain(other).map(|(k, v)| (k, Ordered(v, level.1.filter(|_| v.is_array())))))
                }
                (Value::Array(items), level) => s.collect_seq(items.iter().map(|v| Ordered(v, level))),
                (value, _) => value.serialize(s),
            }
        }
    }
    Ok(serde_json::to_string_pretty(&Ordered(log, Some(&LOG)))?)
}

fn row(store: &Store, all: &HashMap<String, Arc<Value>>, id: &str, node: &Value) -> Result<Value> {
    let parent = strings(node, "parents").next().and_then(|p| all.get(p));
    let before = match parent {
        Some(p) if p["root"] == node["root"] => return Ok(line(id, node, vec![], vec![])),
        Some(p) => Tracks::read(store, text(p, "root"))?,
        None => Tracks { project: Arc::new(json!({})), all: vec![] },
    };
    let after = Tracks::read(store, text(node, "root"))?;
    let mut fields = differing(&before.project, &after.project, "tracks");
    if parent.is_none() || !before.ids().eq(after.ids()) {
        fields.push("tracks".into());
        fields.sort();
    }
    let ids: BTreeSet<&str> = before.ids().chain(after.ids()).collect();
    let mut tracks = vec![];
    for id in ids {
        let (op, keys) = match (before.get(id), after.get(id)) {
            (None, _) => ("added", vec![]),
            (_, None) => ("removed", vec![]),
            (Some(a), Some(b)) if a.1 == b.1 => continue,
            (Some(a), Some(b)) => ("modified", differing(&a.2, &b.2, "")),
        };
        if op != "modified" || !keys.is_empty() {
            tracks.push(json!({"id": id, "op": op, "keys": keys}))
        }
    }
    Ok(line(id, node, fields, tracks))
}
fn line(id: &str, node: &Value, song_keys: Vec<String>, tracks: Vec<Value>) -> Value {
    json!({
        "id": id, "parents": node["parents"], "time": node["time"], "author": node["author"]["kind"],
        "song_keys": song_keys, "tracks": tracks,
    })
}
fn differing(a: &Value, b: &Value, skip: &str) -> Vec<String> {
    let names = |v: &Value| v.as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect::<BTreeSet<_>>();
    names(a).union(&names(b)).filter(|k| *k != skip && a.get(k.as_str()) != b.get(k.as_str())).cloned().collect()
}

/// Check a log's shape and graph.
pub fn check(log: &Value) -> Result<Value> {
    schema::validate(Schema::Log, log, "Log")?;
    let mut nodes: HashMap<&str, &Value> = HashMap::new();
    for row in list(log, "checkpoints") {
        let id = text(row, "id");
        need!(nodes.insert(id, row).is_none(), Invalid, "Repeated checkpoint {id}");
        let mut tracks = HashSet::new();
        need!(list(row, "tracks").iter().all(|t| tracks.insert(text(t, "id"))), Invalid, "Repeated track in {id}");
    }
    let names = |name: &str| log[name].as_object().into_iter().flatten().collect::<Vec<_>>();
    let (branches, tags) = (names("branches"), names("tags"));
    if let Some((name, _)) = branches.iter().chain(&tags).find(|(k, _)| k.len() > 128) {
        need!(false, Invalid, "Name too long: {name:?}")
    }
    need!(nodes.is_empty() || log["branches"].get(text(log, "current")).is_some(), Invalid, "current is not a branch");
    let mut reached = HashSet::new();
    let mut queue: Vec<&str> = branches.iter().chain(&tags).filter_map(|(_, v)| v.as_str()).collect();
    while let Some(id) = queue.pop() {
        let Some(node) = nodes.get(id) else {
            need!(false, Invalid, "Missing checkpoint {id}");
            continue;
        };
        if reached.insert(id) {
            queue.extend(strings(node, "parents"))
        }
    }
    need!(reached.len() == nodes.len(), Invalid, "A checkpoint is not reachable from any name");
    // Remove childless checkpoints until none remain. A cycle leaves some behind.
    let mut children: HashMap<&str, usize> = HashMap::new();
    let parents = |id: &str| strings(nodes[id], "parents").collect::<HashSet<_>>();
    for id in nodes.keys() {
        parents(id).into_iter().for_each(|p| *children.entry(p).or_default() += 1)
    }
    let mut ready: Vec<&str> = nodes.keys().filter(|id| !children.contains_key(*id)).copied().collect();
    let mut removed = 0;
    while let Some(id) = ready.pop() {
        removed += 1;
        for parent in parents(id) {
            let left = children.get_mut(parent).expect("counted above");
            *left -= 1;
            if *left == 0 {
                ready.push(parent)
            }
        }
    }
    need!(removed == nodes.len(), Invalid, "Checkpoints form a cycle");
    Ok(json!({
        "kind": "log", "checkpoints": nodes.len(), "versions": branches.len(), "tags": tags.len(),
    }))
}
