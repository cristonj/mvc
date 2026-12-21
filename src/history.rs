//! Questions about the graph of checkpoints.
use crate::{
    diff,
    error::{fail, need},
    json::{is_hash, is_hex, strings, text},
    keys::{self, Tracks},
    store::{self, Refs, Store, is_version},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
    sync::Arc,
};

/// A checkpoint and its hash.
pub type Node = (String, Arc<Value>);

pub fn parents(node: &Value) -> impl DoubleEndedIterator<Item = &str> {
    strings(node, "parents")
}

/// Find the checkpoint someone means: `HEAD`, a version, a tag, a whole name
/// such as `stash/1`, a hash or its start, then any number of `~N` and `^N`.
pub fn find(store: &Store, refs: &Refs, head: &str, typed: &str) -> Result<String> {
    if let Some(hash) = named(refs, head, typed) {
        return Ok(hash);
    }
    if let Some(at) = typed.rfind(['~', '^']) {
        let (before, rest) = typed.split_at(at);
        let count = &rest[1..];
        let count: usize = match count {
            "" => 1,
            n => match n.parse() {
                Ok(n) => n,
                Err(_) => fail!(Usage, "Expected a number after {:?} in {typed:?}", &rest[..1]),
            },
        };
        let mut hash = find(store, refs, head, if before.is_empty() { "HEAD" } else { before })?;
        let missing = || format!("{typed:?} goes back further than the history");
        if rest.starts_with('~') {
            for _ in 0..count {
                let node = store.checkpoint(&hash)?;
                match parents(&node).next() {
                    Some(p) => hash = p.into(),
                    None => fail!(NotFound, "{}", missing()),
                }
            }
        } else if count > 0 {
            let node = store.checkpoint(&hash)?;
            match parents(&node).nth(count - 1) {
                Some(p) => hash = p.into(),
                None => fail!(NotFound, "{}", missing()),
            }
        }
        return Ok(hash);
    }
    if is_hash(typed) && store.checkpoint(typed).is_ok() {
        return Ok(typed.into());
    }
    if typed.len() >= 4 && typed.len() < 64 && is_hex(typed, typed.len()) {
        // The folder names are the first two digits, so this reads one folder.
        let folder = store.dir().join("objects").join(&typed[..2]);
        let mut found = vec![];
        for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let hash = format!("{}{}", &typed[..2], name.split('.').next().unwrap_or_default());
            if hash.starts_with(typed) && is_hash(&hash) && store.checkpoint(&hash).is_ok() {
                found.push(hash)
            }
        }
        match found.len() {
            0 => {}
            1 => return Ok(found.remove(0)),
            _ => fail!(Usage, "{typed:?} matches {} checkpoints. Use more digits.", found.len()),
        }
    }
    if typed == "HEAD" || typed == head {
        fail!(NotFound, "{head} has no checkpoints yet")
    }
    fail!(NotFound, "No version, tag or checkpoint {typed:?}")
}

fn named(refs: &Refs, head: &str, typed: &str) -> Option<String> {
    let name = if typed == "HEAD" { head } else { typed };
    let request = typed.strip_prefix('#').map(|n| format!("request/{n}"));
    [name.to_owned(), format!("tag/{name}"), request.unwrap_or_default(), format!("remote/{name}")]
        .iter()
        .filter(|n| *n != "HEAD")
        .find_map(|n| refs.get(n))
        .cloned()
}

/// Names that point to each checkpoint, for display.
pub fn labels(refs: &Refs) -> HashMap<&str, Vec<String>> {
    let mut found: HashMap<&str, Vec<String>> = HashMap::new();
    for (name, hash) in refs {
        let label = if is_version(name) {
            name.clone()
        } else if let Some(tag) = name.strip_prefix("tag/") {
            format!("tag: {tag}")
        } else if let Some(remote) = name.strip_prefix("remote/") {
            remote.into()
        } else {
            continue;
        };
        found.entry(hash).or_default().push(label)
    }
    found
}

/// Checkpoints reachable from `tips` and not from `without`, newest first.
/// A checkpoint always comes before its parents.
pub fn list<'a>(
    store: &Store,
    tips: impl IntoIterator<Item = &'a str>,
    without: &[String],
    first_parent: bool,
) -> Result<Vec<Node>> {
    let hidden = if without.is_empty() { HashMap::new() } else { store.walk(without.iter().map(String::as_str))? };
    let tips: Vec<&str> = tips.into_iter().filter(|t| !hidden.contains_key(*t)).collect();
    let mut nodes = if first_parent {
        let mut nodes = HashMap::new();
        for tip in &tips {
            let mut next = Some(tip.to_string());
            while let Some(hash) = next.filter(|h| !hidden.contains_key(h) && !nodes.contains_key(h)) {
                let node = store.checkpoint(&hash)?;
                next = parents(&node).next().map(String::from);
                nodes.insert(hash, node);
            }
        }
        nodes
    } else {
        store.walk(tips.iter().copied())?
    };
    nodes.retain(|h, _| !hidden.contains_key(h));
    let mut children: HashMap<&str, usize> = HashMap::new();
    for node in nodes.values() {
        for parent in parents(node).take(if first_parent { 1 } else { usize::MAX }) {
            *children.entry(parent).or_default() += 1
        }
    }
    let mut ready: BinaryHeap<(&str, &str)> = nodes
        .iter()
        .filter(|(h, _)| !children.contains_key(h.as_str()))
        .map(|(h, n)| (text(n, "time"), h.as_str()))
        .collect();
    let mut sorted = Vec::with_capacity(nodes.len());
    while let Some((_, hash)) = ready.pop() {
        let (hash, node) = nodes.get_key_value(hash).expect("only known checkpoints are queued");
        sorted.push((hash.clone(), node.clone()));
        for parent in parents(node).take(if first_parent { 1 } else { usize::MAX }) {
            let left = children.get_mut(parent).expect("counted above");
            *left -= 1;
            if *left == 0
                && let Some((h, n)) = nodes.get_key_value(parent)
            {
                ready.push((text(n, "time"), h))
            }
        }
    }
    Ok(sorted)
}

/// The newest `count` checkpoints, without reading the whole history.
pub fn newest<'a>(store: &Store, tips: impl IntoIterator<Item = &'a str>, count: usize) -> Result<Vec<Node>> {
    let mut seen = HashSet::new();
    let mut queue = BinaryHeap::new();
    let mut found = vec![];
    let push = |hash: &str, queue: &mut BinaryHeap<(String, String)>| -> Result<()> {
        queue.push((text(&*store.checkpoint(hash)?, "time").to_owned(), hash.to_owned()));
        Ok(())
    };
    for tip in tips {
        if seen.insert(tip.to_owned()) {
            push(tip, &mut queue)?
        }
    }
    while found.len() < count
        && let Some((_, hash)) = queue.pop()
    {
        let node = store.checkpoint(&hash)?;
        for parent in parents(&node) {
            if seen.insert(parent.to_owned()) {
                push(parent, &mut queue)?
            }
        }
        found.push((hash, node));
    }
    Ok(found)
}

const A: u8 = 1;
const B: u8 = 2;
const DONE: u8 = 4;

/// The best common ancestors of two checkpoints. There can be several after
/// two versions were merged into each other.
pub fn merge_bases(store: &Store, a: &str, b: &str) -> Result<Vec<String>> {
    if a == b {
        return Ok(vec![a.into()]);
    }
    // Paint from both ends, newest first, until only shared history is left.
    // Clocks may disagree, so a checkpoint is visited again when it gains paint.
    let mut paint: HashMap<String, u8> = HashMap::new();
    let mut queue = BinaryHeap::new();
    let mut open = 0usize;
    let mut read = 0;
    for (hash, side) in [(a, A), (b, B)] {
        paint.insert(hash.into(), side);
        queue.push((text(&*store.checkpoint(hash)?, "time").to_owned(), hash.to_owned()));
        open += 1;
    }
    let mut waiting: HashSet<String> = [a.to_owned(), b.to_owned()].into();
    let mut common = HashSet::new();
    while open > 0
        && let Some((_, hash)) = queue.pop()
    {
        if !waiting.remove(&hash) {
            continue;
        }
        let colors = paint[&hash];
        if colors & DONE == 0 {
            open -= 1
        }
        let mut give = colors;
        if colors & (A | B) == A | B && colors & DONE == 0 {
            common.insert(hash.clone());
            give |= DONE;
        }
        let node = store.checkpoint(&hash)?;
        read += 1;
        if read == 256 {
            // A long walk: the cache answers faster than separate files.
            store.walk([hash.as_str()])?;
        }
        for parent in parents(&node) {
            let known = paint.get(parent).copied().unwrap_or(0);
            let new = known | give;
            if new == known {
                continue;
            }
            paint.insert(parent.into(), new);
            let was_waiting = waiting.contains(parent);
            if was_waiting && known & DONE == 0 && new & DONE != 0 {
                open -= 1
            }
            if !was_waiting {
                waiting.insert(parent.into());
                queue.push((text(&*store.checkpoint(parent)?, "time").to_owned(), parent.to_owned()));
                if new & DONE == 0 {
                    open += 1
                }
            }
        }
    }
    let mut best: Vec<String> = common.into_iter().filter(|h| paint[h] & DONE == 0).collect();
    best.sort();
    if best.len() > 1 {
        // Rarely, a slow clock hides that one is an ancestor of another.
        let all = best.clone();
        let mut keep = vec![];
        for hash in all {
            let node = store.checkpoint(&hash)?;
            keep.push((hash, store.walk(parents(&node))?));
        }
        best = keep
            .iter()
            .filter(|(h, _)| !keep.iter().any(|(other, below)| other != h && below.contains_key(h)))
            .map(|(h, _)| h.clone())
            .collect();
    }
    Ok(best)
}

pub fn is_ancestor(store: &Store, old: &str, new: &str) -> Result<bool> {
    Ok(old == new || merge_bases(store, old, new)?.iter().any(|h| h == old))
}

/// How many checkpoints only `a` has, and only `b` has.
pub fn ahead_behind(store: &Store, a: &str, b: &str) -> Result<(usize, usize)> {
    if a == b {
        return Ok((0, 0));
    }
    let bases = merge_bases(store, a, b)?;
    Ok((list(store, [a], &bases, false)?.len(), list(store, [b], &bases, false)?.len()))
}

/// The checkpoint that last changed each part of a song.
pub fn blame(store: &Store, tip: &str, key: Option<&str>) -> Result<Vec<Value>> {
    type Items = BTreeMap<String, (String, String)>;
    // Each item with a fingerprint: the hash of its object, or its text.
    let items = |root: &str| -> Result<Items> {
        let songs = Tracks::read(store, root)?;
        let mut found = Items::new();
        let mut add = |place: &keys::Place, print: String| {
            found.insert(place.key.clone(), (place.label.clone(), print));
        };
        for (name, v) in songs.project.as_object().into_iter().flatten() {
            if !matches!(name.as_str(), "kind" | "tracks" | "cues" | "samples") {
                add(&keys::Place::song().field(name), v.to_string())
            }
        }
        for hash in strings(&songs.project, "cues") {
            let cue = store.part(hash, "cue")?;
            add(&keys::Place::cue(text(&cue, "id"), &cue), hash.into());
        }
        for (id, _, track) in &songs.all {
            let place = keys::Place::track(id, text(track, "name"));
            add(&place, Value::from(songs.fields(track)).to_string());
            store.warm(strings(track, "clips").chain(strings(track, "automation")))?;
            for hash in strings(track, "clips") {
                let clip = store.part(hash, "clip")?;
                add(&place.clip(text(&clip, "id"), text(&clip, "name")), hash.into());
            }
            for hash in strings(track, "automation") {
                let lane = store.part(hash, "lane")?;
                let name = keys::target_name(&lane["target"]);
                add(&place.join("automation", "").join(&name, &format!("{name} automation")), hash.into());
            }
        }
        Ok(found)
    };
    // Inside one item, compare every value of it.
    let inside = |root: &str, key: &str| -> Result<Items> {
        let song = song_values(store, root, key)?;
        Ok(song.into_iter().map(|(k, l, v)| (k, (l, v))).collect())
    };
    let read = |root: &str| match key {
        Some(key) => inside(root, key),
        None => items(root),
    };
    let root = store.root(tip)?;
    let mut wanted = read(&root)?;
    need!(!wanted.is_empty(), NotFound, "{} is not in this song", key.unwrap_or("Nothing"));
    let mut cache: HashMap<String, Arc<Items>> = HashMap::new();
    let mut at: HashMap<String, Items> = HashMap::from([(tip.to_owned(), std::mem::take(&mut wanted))]);
    let mut result: BTreeMap<String, Value> = BTreeMap::new();
    // Newest first, so every child hands its items down before its parent runs.
    let mut order: Vec<Node> = list(store, [tip], &[], false)?;
    order.reverse();
    while let Some((hash, node)) = order.pop() {
        let Some(mut mine) = at.remove(&hash) else { continue };
        for parent in parents(&node) {
            let root = store.root(parent)?;
            if !cache.contains_key(&root) {
                // Only the latest few songs are compared again.
                if cache.len() > 16 {
                    cache.clear()
                }
                cache.insert(root.clone(), Arc::new(read(&root)?));
            }
            let theirs = cache[&root].clone();
            let (same, rest): (Items, Items) =
                mine.into_iter().partition(|(k, (_, print))| theirs.get(k).is_some_and(|t| t.1 == *print));
            if !same.is_empty() {
                at.entry(parent.into()).or_default().extend(same)
            }
            mine = rest;
        }
        for (key, (label, _)) in mine {
            result.insert(
                key.clone(),
                json!({
                    "key": key, "label": label, "id": hash, "time": node["time"],
                    "author": node["author"], "summary": node["summary"],
                }),
            );
        }
        if at.is_empty() {
            break;
        }
    }
    Ok(result.into_values().collect())
}

/// Every leaf at or below a key, as `(key, label, text)`.
fn song_values(store: &Store, root: &str, key: &str) -> Result<Vec<(String, String, String)>> {
    let parts = keys::split(key);
    let mut found = vec![];
    fn walk(place: &keys::Place, name: &str, value: &Value, into: &mut Vec<(String, String, String)>) {
        match value {
            Value::Object(map) => {
                for (k, v) in map.iter().filter(|(k, _)| !matches!(k.as_str(), "kind" | "id" | "order")) {
                    walk(&place.field(k), k, v, into)
                }
            }
            Value::Array(items) if keys::is_keyed(name) => {
                for (k, label, v) in keys::keyed(name, items).into_iter().flatten() {
                    into.push(((place.join(&k, &label)).key, place.join(&k, &label).label, v.to_string()))
                }
            }
            v => into.push((place.key.clone(), place.label.clone(), v.to_string())),
        }
    }
    let songs = Tracks::read(store, root)?;
    match parts.first().map(String::as_str) {
        Some("tracks") => {
            let Some((id, _, track)) = parts.get(1).and_then(|id| songs.get(id)) else { return Ok(found) };
            let place = keys::Place::track(id, text(track, "name"));
            if parts.get(2).is_none_or(|p| p != "clips" && p != "automation") {
                walk(&place, "", &songs.fields(track).into(), &mut found)
            }
            store.warm(strings(track, "clips"))?;
            for hash in strings(track, "clips") {
                let clip = store.part(hash, "clip")?;
                if parts.get(3).is_none_or(|p| p == text(&clip, "id")) {
                    walk(&place.clip(text(&clip, "id"), text(&clip, "name")), "", &clip, &mut found)
                }
            }
            for hash in strings(track, "automation") {
                let lane = store.part(hash, "lane")?;
                let name = keys::target_name(&lane["target"]);
                walk(&place.join("automation", "").join(&name, &name), "", &lane, &mut found)
            }
        }
        Some("cues") => {
            for hash in strings(&songs.project, "cues") {
                let cue = store.part(hash, "cue")?;
                walk(&keys::Place::cue(text(&cue, "id"), &cue), "", &cue, &mut found)
            }
        }
        _ => {
            let mut song = (*songs.project).clone();
            for name in ["tracks", "cues", "samples"] {
                song.as_object_mut().unwrap().remove(name);
            }
            walk(&keys::Place::song(), "", &song, &mut found)
        }
    }
    found.retain(|(k, ..)| keys::covers(key, k));
    Ok(found)
}

/// The checkpoint that best halves the range between good and bad, and how many
/// are left. `None` once only the first bad one remains.
pub fn halve(store: &Store, bad: &str, good: &[String], skip: &[String]) -> Result<(Option<String>, usize)> {
    let all = list(store, [bad], good, false)?;
    let known: HashMap<&str, usize> = all.iter().enumerate().map(|(i, (h, _))| (h.as_str(), i)).collect();
    // Count the suspects below each candidate, with one bit set for each.
    let words = all.len().div_ceil(64);
    let mut below = vec![vec![0u64; words]; all.len()];
    for i in (0..all.len()).rev() {
        let mut mine = vec![0u64; words];
        mine[i / 64] |= 1 << (i % 64);
        for parent in parents(&all[i].1).filter_map(|p| known.get(p)) {
            mine.iter_mut().zip(&below[*parent]).for_each(|(a, b)| *a |= b)
        }
        below[i] = mine;
    }
    let best = all
        .iter()
        .enumerate()
        .filter(|(_, (h, _))| h != bad && !skip.contains(h))
        .max_by_key(|(i, _)| {
            let count: usize = below[*i].iter().map(|w| w.count_ones() as usize).sum();
            count.min(all.len() - count)
        })
        .map(|(_, (h, _))| h.clone());
    Ok((best, all.len()))
}

/// What a checkpoint changed, measured against its first parent.
pub fn changes(store: &Store, node: &Value) -> Result<Vec<diff::Change>> {
    let before = match parents(node).next() {
        Some(p) => Some(store.root(p)?),
        None => None,
    };
    diff::diff(store, before.as_deref(), text(node, "root"))
}

/// Which version a merge should be described with.
pub fn describe(refs: &Refs, typed: &str, hash: &str) -> String {
    if store::versions(refs).any(|(k, _)| k == typed) || refs.contains_key(&format!("tag/{typed}")) {
        return typed.into();
    }
    match store::versions(refs).find(|(_, v)| *v == hash) {
        Some((name, _)) => name.into(),
        None => hash[..8].into(),
    }
}
