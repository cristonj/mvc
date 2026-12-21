//! What changed between two songs, matched by identity.
use crate::{
    json::{Object, list, number, strings, text},
    keys::{self, Place, Tracks, keyed, plain},
    store::Store,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Added,
    Removed,
    Changed,
    Moved,
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub key: String,
    pub op: Op,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Value>,
}

/// A few facts about a track, clip, lane or cue, instead of all of it.
pub fn brief(value: &Value) -> Value {
    match text(value, "kind") {
        "track" => json!({
            "id": value["id"], "name": value["name"], "sound": value["sound"],
            "clips": list(value, "clips").len(),
        }),
        "clip" => {
            let mut v = json!({
                "id": value["id"], "name": value["name"], "start": value["start"], "length": value["length"],
            });
            match value.get("sample").filter(|s| s.is_string()) {
                Some(hash) => v["sample"] = hash.clone(),
                None => v["notes"] = list(value, "notes").len().into(),
            }
            v
        }
        "lane" => json!({"id": value["id"], "target": value["target"], "points": list(value, "points").len()}),
        "cue" => json!({"id": value["id"], "start": value["start"], "text": value["text"], "lyric": value["lyric"]}),
        _ => value.clone(),
    }
}

struct Diff<'a> {
    store: &'a Store,
    changes: Vec<Change>,
}

/// Compare two songs. Without `old`, everything in `new` is an addition.
pub fn diff(store: &Store, old: Option<&str>, new: &str) -> Result<Vec<Change>> {
    let mut d = Diff { store, changes: vec![] };
    if old != Some(new) {
        d.song(old, new)?
    }
    Ok(d.changes)
}

type Placed = HashMap<String, (String, Arc<Value>)>;

impl Diff<'_> {
    fn add(&mut self, place: &Place, op: Op, old: Option<Value>, new: Option<Value>) {
        self.changes.push(Change { key: place.key.clone(), op, label: place.label.clone(), old, new })
    }

    fn song(&mut self, old: Option<&str>, new: &str) -> Result<()> {
        let a = old.map_or_else(|| Ok(Tracks::empty()), |r| Tracks::read(self.store, r))?;
        let b = Tracks::read(self.store, new)?;
        let skip = ["kind", "tracks", "cues", "samples"];
        self.members(&Place::song(), a.project.as_object().unwrap(), b.project.as_object().unwrap(), &skip);

        // Track order matters only among tracks on both sides.
        let (in_a, in_b): (HashSet<_>, HashSet<_>) = (a.ids().collect(), b.ids().collect());
        let left: Vec<_> = a.ids().filter(|i| in_b.contains(i)).collect();
        let right: Vec<_> = b.ids().filter(|i| in_a.contains(i)).collect();
        if left != right {
            let place = Place { key: "/tracks".into(), label: "Track order".into() };
            self.add(&place, Op::Moved, Some(json!(left)), Some(json!(right)))
        }
        let same_order = a.ids().eq(b.ids());

        // Clips are compared across the song, because they move between tracks.
        let mut before = Placed::new();
        let mut after = Placed::new();
        self.collect(&a, &b, &mut before)?;
        self.collect(&b, &a, &mut after)?;

        for (id, hash, track) in &b.all {
            let place = Place::track(id, text(track, "name"));
            match a.get(id) {
                None => self.add(&place, Op::Added, None, Some(brief(track))),
                Some((_, h, t)) => {
                    if h != hash || !(same_order || !keys::has_routes(track) && !keys::has_routes(t)) {
                        self.members(&place, &a.fields(t), &b.fields(track), &[]);
                    }
                    if h != hash {
                        self.lanes(&place, t, track)?;
                    }
                }
            }
            let mut mine: Vec<_> = after.iter().filter(|(_, (t, _))| t == id).collect();
            mine.sort_by(|a, b| number(&a.1.1, "start").total_cmp(&number(&b.1.1, "start")).then(a.0.cmp(b.0)));
            for (clip_id, (_, clip)) in mine {
                let place = place.clip(clip_id, text(clip, "name"));
                match before.get(clip_id) {
                    // An added track already stands for the clips it came with.
                    None if a.get(id).is_none() => {}
                    None => self.add(&place, Op::Added, None, Some(brief(clip))),
                    Some((from, old)) => {
                        if from != id {
                            let name = |s: &Tracks, id: &str| json!({"track": id, "name": s.get(id).map(|t| text(&t.2, "name").to_owned())});
                            self.add(&place, Op::Moved, Some(name(&a, from)), Some(name(&b, id)))
                        }
                        self.clip(&place, old, clip)
                    }
                }
            }
        }
        for (id, _, track) in &a.all {
            let place = Place::track(id, text(track, "name"));
            if !in_b.contains(id.as_str()) {
                self.add(&place, Op::Removed, Some(brief(track)), None);
                continue;
            }
            let mut gone: Vec<_> = before.iter().filter(|(c, (t, _))| t == id && !after.contains_key(*c)).collect();
            gone.sort_by(|a, b| number(&a.1.1, "start").total_cmp(&number(&b.1.1, "start")));
            for (clip_id, (_, clip)) in gone {
                self.add(&place.clip(clip_id, text(clip, "name")), Op::Removed, Some(brief(clip)), None)
            }
        }
        self.cues(&a.project, &b.project)
    }

    /// Clips of one song that the same track of the other song does not have.
    fn collect(&self, from: &Tracks, other: &Tracks, into: &mut Placed) -> Result<()> {
        let mut wanted = vec![];
        for (id, hash, track) in &from.all {
            let twin = other.get(id);
            if twin.is_some_and(|t| t.1 == *hash) {
                continue;
            }
            let shared: HashSet<_> = twin.iter().flat_map(|t| strings(&t.2, "clips")).collect();
            wanted.extend(strings(track, "clips").filter(|h| !shared.contains(h)).map(|h| (id, h)));
        }
        self.store.warm(wanted.iter().map(|(_, h)| *h))?;
        for (id, hash) in wanted {
            let clip = self.store.part(hash, "clip")?;
            into.insert(text(&clip, "id").into(), (id.clone(), clip));
        }
        Ok(())
    }

    fn lanes(&mut self, place: &Place, old: &Value, new: &Value) -> Result<()> {
        let read = |track: &Value| -> Result<BTreeMap<String, Arc<Value>>> {
            strings(track, "automation")
                .map(|h| self.store.part(h, "lane").map(|l| (keys::target_name(&l["target"]), l)))
                .collect()
        };
        let (old, new) = (read(old)?, read(new)?);
        let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        for name in names {
            let place = place.join("automation", "").join(name, &format!("{} automation", name.replace('_', " ")));
            match (old.get(name), new.get(name)) {
                (Some(a), Some(b)) if a == b => {}
                (Some(a), Some(b)) => {
                    let (a, b) = (a.as_object().unwrap(), b.as_object().unwrap());
                    self.members(&place, a, b, &["kind", "id", "target"])
                }
                (a, b) => {
                    let op = if a.is_none() { Op::Added } else { Op::Removed };
                    self.add(&place, op, a.map(|v| brief(v)), b.map(|v| brief(v)))
                }
            }
        }
        Ok(())
    }

    fn clip(&mut self, place: &Place, old: &Value, new: &Value) {
        if old == new {
            return;
        }
        let (a, b) = (old.as_object().unwrap(), new.as_object().unwrap());
        self.members(place, a, b, &["kind", "id", "order"]);
        // The stored order is not audible, but it is still a difference.
        if a.get("order") != b.get("order") && a.get("notes") == b.get("notes") {
            self.add(&place.field("order"), Op::Changed, None, None)
        }
    }

    fn cues(&mut self, a: &Value, b: &Value) -> Result<()> {
        let shared: HashSet<_> = strings(a, "cues").collect();
        let read = |from: &Value, skip: &HashSet<&str>| -> Result<Vec<Arc<Value>>> {
            let hashes: Vec<_> = strings(from, "cues").filter(|h| !skip.contains(h)).collect();
            self.store.warm(hashes.iter().copied())?;
            hashes.into_iter().map(|h| self.store.part(h, "cue")).collect()
        };
        let old = read(a, &strings(b, "cues").collect())?;
        let new = read(b, &shared)?;
        let find = |all: &[Arc<Value>], id: &str| all.iter().find(|c| text(c, "id") == id).cloned();
        for cue in &new {
            let place = Place::cue(text(cue, "id"), cue);
            match find(&old, text(cue, "id")) {
                None => self.add(&place, Op::Added, None, Some(brief(cue))),
                Some(before) => {
                    self.members(&place, before.as_object().unwrap(), cue.as_object().unwrap(), &["kind", "id"])
                }
            }
        }
        for cue in &old {
            if find(&new, text(cue, "id")).is_none() {
                self.add(&Place::cue(text(cue, "id"), cue), Op::Removed, Some(brief(cue)), None)
            }
        }
        Ok(())
    }

    fn members(&mut self, place: &Place, a: &Object, b: &Object, skip: &[&str]) {
        let names: BTreeSet<_> = a.keys().chain(b.keys()).collect();
        for name in names {
            let (old, new) = (a.get(name), b.get(name));
            if old != new && !skip.contains(&name.as_str()) {
                self.value(&place.field(name), name, old, new)
            }
        }
    }

    fn value(&mut self, place: &Place, name: &str, old: Option<&Value>, new: Option<&Value>) {
        if old == new {
            return;
        }
        match (old, new) {
            (Some(Value::Object(a)), Some(Value::Object(b))) => self.members(place, a, b, &[]),
            (Some(Value::Array(_)) | None, Some(Value::Array(_)) | None) if keys::is_keyed(name) => {
                let items =
                    |v: Option<&Value>| -> Vec<Value> { v.and_then(Value::as_array).cloned().unwrap_or_default() };
                let (a, b) = (items(old), items(new));
                let (Some(a), Some(b)) = (keyed(name, &a), keyed(name, &b)) else {
                    return self.add(place, Op::Changed, old.cloned(), new.cloned());
                };
                let before: HashMap<_, _> = a.iter().map(|(k, _, v)| (k.as_str(), *v)).collect();
                let after: HashSet<_> = b.iter().map(|(k, ..)| k.as_str()).collect();
                let count = self.changes.len();
                for (key, label, item) in &b {
                    let place = place.join(key, label);
                    match before.get(key.as_str()) {
                        None => self.add(&place, Op::Added, None, Some((*item).clone())),
                        Some(old) if name == "notes" || !item.is_object() => {
                            if old != item {
                                self.add(&place, Op::Changed, Some((*old).clone()), Some((*item).clone()))
                            }
                        }
                        Some(old) => self.value(&place, "", Some(old), Some(item)),
                    }
                }
                for (key, label, item) in &a {
                    if !after.contains(key.as_str()) {
                        self.add(&place.join(key, label), Op::Removed, Some((*item).clone()), None)
                    }
                }
                if self.changes.len() == count {
                    self.add(place, Op::Moved, None, None)
                }
            }
            _ => self.add(place, Op::Changed, old.cloned(), new.cloned()),
        }
    }
}

// Words

fn say(value: &Value) -> String {
    match value {
        Value::Null => "none".into(),
        Value::Bool(b) => if *b { "on" } else { "off" }.into(),
        Value::Number(n) => plain(n.as_f64().unwrap_or_default()),
        Value::String(s) => s.clone(),
        v => {
            let text = v.to_string();
            if text.chars().count() > 60 { text.chars().take(57).chain("...".chars()).collect() } else { text }
        }
    }
}

fn count(n: &Value, word: &str) -> String {
    format!("{n} {word}{}", if n.as_u64() == Some(1) { "" } else { "s" })
}

impl Change {
    /// One line for people, without its place.
    pub fn detail(&self) -> String {
        let note = self.key.contains("/notes/");
        let show = |v: &Value| match (note, v.as_array()) {
            (true, Some(row)) => format!(
                "{}, velocity {}",
                match row.get(2).and_then(Value::as_f64).unwrap_or_default() {
                    1. => "1 beat".into(),
                    length => format!("{} beats", plain(length)),
                },
                plain(row.get(3).and_then(Value::as_f64).unwrap_or_default())
            ),
            _ => match (v.get("start"), v.get("notes"), v.get("sound")) {
                (Some(start), Some(notes), _) => format!("beat {}, {}", say(start), count(notes, "note")),
                (Some(start), ..) => format!("beat {}", say(start)),
                (_, _, Some(sound)) => format!("{}, {}", say(sound), count(&v["clips"], "clip")),
                _ => say(v),
            },
        };
        match (self.op, &self.old, &self.new) {
            (Op::Moved, Some(a), Some(b)) if a.get("track").is_some() => {
                format!("{} to {}", say(&a["name"]), say(&b["name"]))
            }
            (Op::Moved, ..) => String::new(),
            (_, Some(a), Some(b)) => format!("{} to {}", show(a), show(b)),
            (Op::Changed, Some(a), None) => format!("{} to none", show(a)),
            (_, a, b) => a.as_ref().or(b.as_ref()).map(show).unwrap_or_default(),
        }
    }
}

/// A one-line description of a set of changes, for an empty summary.
pub fn describe(changes: &[Change]) -> String {
    // Group by the track or song field, so 40 edited notes are one phrase.
    let mut groups: Vec<(String, Vec<&Change>)> = vec![];
    for change in changes {
        let parts = keys::split(&change.key);
        let depth = match parts.first().map(String::as_str) {
            Some("tracks") if parts.get(2).is_some_and(|p| p == "clips") => 4,
            Some("tracks") => 3,
            Some("cues") => 2,
            _ => 1,
        };
        let group = parts[..depth.min(parts.len())].join("/");
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, all)) => all.push(change),
            None => groups.push((group, vec![change])),
        }
    }
    let phrases: Vec<String> = groups
        .iter()
        .map(|(_, all)| {
            let first = all[0];
            let verb = match first.op {
                Op::Added => "Added",
                Op::Removed => "Removed",
                Op::Moved => "Moved",
                Op::Changed => "Changed",
            };
            if let [only] = all.as_slice() {
                return match (only.op, only.detail()) {
                    (Op::Changed, detail) if detail.len() < 40 && !detail.is_empty() => {
                        format!("{} {detail}", only.label)
                    }
                    _ => format!("{verb} {}", only.label),
                };
            }
            // The shared part of the labels is the clip or track.
            let label: Vec<_> = first.label.split(" / ").collect();
            let common = all
                .iter()
                .fold(label.len(), |n, c| n.min(c.label.split(" / ").zip(&label).take_while(|(a, b)| a == *b).count()));
            let notes = all.iter().filter(|c| c.key.contains("/notes/")).count();
            let what = if notes == all.len() { format!("{notes} notes in ") } else { String::new() };
            format!("Edited {what}{}", label[..common.max(1)].join(" / "))
        })
        .collect();
    match phrases.len() {
        0 => "No changes".into(),
        1..=2 => phrases.join(", "),
        n => format!("{}, {} and {} more", phrases[0], phrases[1], n - 2),
    }
}

/// Whether two songs hold the same music, even if stored differently.
pub fn same(store: &Store, a: &str, b: &str) -> Result<bool> {
    Ok(a == b || diff(store, Some(a), b)?.is_empty())
}
