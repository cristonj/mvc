//! Three-way musical merge.
//!
//! Tracks and clips are matched by ID, notes by pitch and start, and points by
//! beat. Both sides win wherever they changed different things. The idea of
//! matching by identity and keeping rejected clips muted on an alternates track
//! follows Vibe's merge (MIT, <https://github.com/cristonj/Vibe-DAW>).
//!
//! One engine serves many commands. Reverting merges the parent of a checkpoint
//! over it, picking merges a checkpoint over its parent, and a partial restore
//! merges with a filter.
use crate::{
    diff::brief,
    json::{Object, derived_id, list, number, strings, text},
    keys::{self, Place, Tracks, covers, reroute},
    song,
    store::Store,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

/// How to settle a conflict.
#[derive(Clone, Debug, PartialEq)]
pub enum Side {
    Ours,
    Theirs,
    /// Return to what both sides started from.
    Base,
    /// Keep ours, and put their clip, muted, on an alternates track.
    Both,
    /// Leave overlapping clips where they are.
    Keep,
    Value(Value),
}
impl Side {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Ours => "ours".into(),
            Self::Theirs => "theirs".into(),
            Self::Base => "base".into(),
            Self::Both => "both".into(),
            Self::Keep => "keep".into(),
            Self::Value(v) => json!({ "value": v }),
        }
    }
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(match value.as_str() {
            Some("ours") => Self::Ours,
            Some("theirs") => Self::Theirs,
            Some("base") => Self::Base,
            Some("both") => Self::Both,
            Some("keep") => Self::Keep,
            _ => Self::Value(value.get("value")?.clone()),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// Both sides changed the same value.
    Value,
    /// One side removed what the other changed.
    Removed,
    /// Both sides put clips in the same place.
    Overlap,
}

#[derive(Clone, Debug, Serialize)]
pub struct Conflict {
    pub key: String,
    pub reason: Reason,
    pub label: String,
    pub base: Value,
    pub ours: Value,
    pub theirs: Value,
    /// The answers that `resolve` accepts here.
    pub choices: Vec<&'static str>,
}

pub type Choices = BTreeMap<String, Side>;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Take only their changes at or below these keys. Empty takes all.
    pub only: Vec<String>,
    /// Leave out their changes at or below these keys.
    pub except: Vec<String>,
    pub choices: Choices,
    /// Settle every other conflict this way.
    pub prefer: Option<Side>,
}

#[derive(Clone, Debug)]
pub struct Merged {
    /// The merged song. Unsettled conflicts hold our side.
    pub root: String,
    pub conflicts: Vec<Conflict>,
    /// Why the merged song breaks a rule, although each side was fine.
    pub problem: Option<String>,
}

#[derive(PartialEq)]
enum Take {
    All,
    Some,
    None,
}

type Clip = Arc<Value>;

struct Merge<'a> {
    store: &'a Store,
    options: &'a Options,
    conflicts: Vec<Conflict>,
    /// Their clips to keep: the track, our clip's ID and the clip.
    alternates: Vec<(String, String, Clip)>,
    /// The clip being merged, for conflicts inside it.
    current: Option<(String, String, Clip)>,
}

pub fn merge(store: &Store, base: Option<&str>, ours: &str, theirs: &str, options: &Options) -> Result<Merged> {
    let whole = options.only.is_empty() && options.except.is_empty();
    if ours == theirs || base == Some(theirs) {
        return Ok(Merged { root: ours.into(), conflicts: vec![], problem: None });
    }
    if whole && base == Some(ours) {
        return Ok(Merged { root: theirs.into(), conflicts: vec![], problem: None });
    }
    let mut m = Merge { store, options, conflicts: vec![], alternates: vec![], current: None };
    let mut root = m.song(base, ours, theirs)?;
    // A typed answer gets the form that a song file would give it.
    let typed = options.choices.values().any(|c| matches!(c, Side::Value(_)));
    let tidy = if typed { settled_form(store, &root) } else { Ok(root.clone()) };
    let problem = match tidy {
        Ok(tidy) => {
            root = tidy;
            song::validate(store, &root).err()
        }
        Err(e) => Some(e),
    };
    let problem = problem.map(|e| e.to_string());
    Ok(Merged { root, conflicts: m.conflicts, problem })
}

fn settled_form(store: &Store, root: &str) -> Result<String> {
    let split = song::split(store, song::nested(store, root)?)?;
    relist(store, store.part(&split, "project")?.as_object().unwrap().clone())
}

/// Where a clip is on one side: its track, and the clip.
type Placed = HashMap<String, (String, Clip)>;

impl Merge<'_> {
    fn take(&self, key: &str) -> Take {
        let o = self.options;
        if o.except.iter().any(|p| covers(p, key)) {
            return Take::None;
        }
        let partial = o.except.iter().any(|p| covers(key, p));
        if o.only.is_empty() || o.only.iter().any(|p| covers(p, key)) {
            return if partial { Take::Some } else { Take::All };
        }
        if o.only.iter().any(|p| covers(key, p)) { Take::Some } else { Take::None }
    }

    /// The side for a conflict. An unsettled one is recorded and stays ours.
    fn settle(
        &mut self,
        place: &Place,
        reason: Reason,
        base: Option<&Value>,
        ours: Option<&Value>,
        theirs: Option<&Value>,
    ) -> Side {
        let choices = &self.options.choices;
        // The nearest answer wins, so a whole clip can be settled at once.
        let chosen = choices.iter().filter(|(k, _)| covers(k, &place.key)).max_by_key(|(k, _)| k.len());
        let in_clip = self.current.is_some() || reason == Reason::Overlap;
        let side = chosen.map(|(_, s)| s).or(self.options.prefer.as_ref());
        match side {
            // An answer that does not fit here leaves the conflict open.
            Some(Side::Both) if !in_clip => {}
            Some(Side::Keep) if reason != Reason::Overlap => {}
            Some(Side::Base) if reason == Reason::Overlap => {}
            Some(Side::Value(_)) if reason != Reason::Value => {}
            Some(side) => {
                if *side == Side::Both
                    && reason != Reason::Overlap
                    && let Some(clip) = &self.current
                    && !self.alternates.iter().any(|a| a.1 == clip.1)
                {
                    self.alternates.push(clip.clone())
                }
                return side.clone();
            }
            None => {}
        }
        let mut choices = vec!["ours", "theirs"];
        if reason != Reason::Overlap {
            choices.push("base")
        }
        if in_clip {
            choices.push("both")
        }
        match reason {
            Reason::Overlap => choices.push("keep"),
            Reason::Value => choices.push("value"),
            Reason::Removed => {}
        }
        let show = |v: Option<&Value>| v.map_or(Value::Null, brief);
        self.conflicts.push(Conflict {
            key: place.key.clone(),
            reason,
            label: place.label.clone(),
            base: show(base),
            ours: show(ours),
            theirs: show(theirs),
            choices,
        });
        Side::Ours
    }
    fn pick(
        &mut self,
        place: &Place,
        reason: Reason,
        base: Option<&Value>,
        ours: Option<&Value>,
        theirs: Option<&Value>,
    ) -> Option<Value> {
        match self.settle(place, reason, base, ours, theirs) {
            Side::Theirs => theirs.cloned(),
            Side::Base => base.cloned(),
            Side::Value(v) => (!v.is_null()).then_some(v),
            _ => ours.cloned(),
        }
    }

    fn value(
        &mut self,
        place: &Place,
        name: &str,
        base: Option<&Value>,
        ours: Option<&Value>,
        theirs: Option<&Value>,
    ) -> Option<Value> {
        if theirs == base || theirs == ours {
            return ours.cloned();
        }
        let take = self.take(&place.key);
        if take == Take::None {
            return ours.cloned();
        }
        if ours == base && take == Take::All {
            return theirs.cloned();
        }
        match (ours, theirs) {
            (Some(Value::Object(o)), Some(Value::Object(t))) => {
                let empty = Object::new();
                let b = base.and_then(Value::as_object).unwrap_or(&empty);
                return Some(self.members(place, b, o, t, &[]).into());
            }
            (Some(Value::Array(_)) | None, Some(Value::Array(_)) | None) if keys::is_keyed(name) => {
                if let Some(merged) = self.items(place, name, base, ours, theirs) {
                    return (!merged.is_empty()).then(|| merged.into());
                }
            }
            _ => {}
        }
        if take == Take::Some {
            return ours.cloned();
        }
        let reason = if ours.is_none() || theirs.is_none() { Reason::Removed } else { Reason::Value };
        self.pick(place, reason, base, ours, theirs)
    }

    fn members(&mut self, place: &Place, base: &Object, ours: &Object, theirs: &Object, skip: &[&str]) -> Object {
        let mut merged = ours.clone();
        let names: BTreeSet<_> = base.keys().chain(theirs.keys()).collect();
        for name in names.into_iter().filter(|n| !skip.contains(&n.as_str())) {
            let (b, o, t) = (base.get(name), ours.get(name), theirs.get(name));
            if t == b || t == o {
                continue;
            }
            match self.value(&place.field(name), name, b, o, t) {
                Some(v) => merged.insert(name.clone(), v),
                None => merged.remove(name),
            };
        }
        merged
    }

    /// Merge a list whose items have identities.
    fn items(
        &mut self,
        place: &Place,
        name: &str,
        base: Option<&Value>,
        ours: Option<&Value>,
        theirs: Option<&Value>,
    ) -> Option<Vec<Value>> {
        let all = |v: Option<&Value>| -> Vec<Value> { v.and_then(Value::as_array).cloned().unwrap_or_default() };
        let (base, ours, theirs) = (all(base), all(ours), all(theirs));
        let (b, o, t) = (keys::keyed(name, &base)?, keys::keyed(name, &ours)?, keys::keyed(name, &theirs)?);
        if name == "notes" {
            return Some(self.notes(place, &base, &ours, &theirs));
        }
        let find = |all: &[(String, String, &Value)], key: &str| {
            all.iter().find(|(k, ..)| k == key).map(|(.., v)| (*v).clone())
        };
        let mut merged: Vec<(String, Value)> = vec![];
        let ids = |all: &[(String, String, &Value)]| all.iter().map(|(k, ..)| k.clone()).collect::<Vec<_>>();
        for key in order(&ids(&b), &ids(&o), &ids(&t)) {
            let label = o.iter().chain(&t).chain(&b).find(|(k, ..)| *k == key).map(|(_, l, _)| l.clone());
            let place = place.join(&key, &label.unwrap_or_default());
            let (b, o, t) = (find(&b, &key), find(&o, &key), find(&t, &key));
            if let Some(v) = self.value(&place, "", b.as_ref(), o.as_ref(), t.as_ref()) {
                merged.push((key, v))
            }
        }
        let by = match name {
            "inserts" | "grooves" | "keyswitches" => None,
            "words" => Some("start"),
            _ => Some("beat"),
        };
        if name == "settings" {
            merged.sort_by_key(|(_, v)| v[0].as_u64());
        } else if let Some(by) = by {
            merged.sort_by(|a, b| number(&a.1, by).total_cmp(&number(&b.1, by)));
        }
        Some(merged.into_iter().map(|(_, v)| v).collect())
    }

    fn notes(&mut self, place: &Place, base: &[Value], ours: &[Value], theirs: &[Value]) -> Vec<Value> {
        // Several notes may share a pitch and start. Equal rows pair up first.
        type Slot<'v> = [Option<&'v Value>; 3];
        let at = |v: &Value| (v[1].as_f64().unwrap_or(0.).to_bits(), v[0].as_u64().unwrap_or(0));
        let mut groups: BTreeMap<(u64, u64), [Vec<&Value>; 3]> = BTreeMap::new();
        for (side, notes) in [base, ours, theirs].into_iter().enumerate() {
            for note in notes {
                groups.entry(at(note)).or_default()[side].push(note)
            }
        }
        let mut merged = vec![];
        for [b, o, t] in groups.into_values() {
            if o == t || t == b {
                merged.extend(o.into_iter().cloned());
                continue;
            }
            let mut slots: Vec<Slot> = b.into_iter().map(|v| [Some(v), None, None]).collect();
            for (side, notes) in [(1, o), (2, t)] {
                let mut rest = vec![];
                for note in notes {
                    // Prefer an equal note, from the base or from the other side.
                    match slots.iter_mut().find(|s| s[side].is_none() && s.iter().flatten().any(|v| *v == note)) {
                        Some(slot) => slot[side] = Some(note),
                        None => rest.push(note),
                    }
                }
                for note in rest {
                    match slots.iter_mut().find(|s| s[side].is_none() && s[0].is_some()) {
                        Some(slot) => slot[side] = Some(note),
                        // Two new notes in the same place are one conflict.
                        None => match slots.iter_mut().find(|s| s[side].is_none() && s[0].is_none()) {
                            Some(slot) => slot[side] = Some(note),
                            None => {
                                let mut slot = [None; 3];
                                slot[side] = Some(note);
                                slots.push(slot)
                            }
                        },
                    }
                }
            }
            for (i, slot) in slots.into_iter().enumerate() {
                let Some(any) = slot.iter().flatten().next() else { continue };
                let (mut key, label) = keys::element("notes", any).unwrap_or_default();
                if i > 0 {
                    key = format!("{key}#{}", i + 1)
                }
                let place = place.join(&key, &label);
                // Length, velocity and expression merge separately.
                let open = |v: Option<&Value>| {
                    v.map(|v| {
                        let names = ["duration", "velocity", "expression"];
                        let row = v.as_array().into_iter().flatten().skip(2).cloned();
                        Value::Object(names.into_iter().map(String::from).zip(row).collect())
                    })
                };
                let [b, o, t] = slot.map(open);
                if let Some(v) = self.value(&place, "", b.as_ref(), o.as_ref(), t.as_ref()) {
                    let mut row = vec![any[0].clone(), any[1].clone()];
                    row.extend(["duration", "velocity", "expression"].iter().filter_map(|n| v.get(*n).cloned()));
                    merged.push(row.into())
                }
            }
        }
        // Groups are ordered by the bits of a positive number, which is by beat.
        merged
    }

    // Songs

    fn song(&mut self, base: Option<&str>, ours: &str, theirs: &str) -> Result<String> {
        let store = self.store;
        let b = base.map_or_else(|| Ok(Tracks::empty()), |r| Tracks::read(store, r))?;
        let (o, t) = (Tracks::read(store, ours)?, Tracks::read(store, theirs)?);
        let mut project = self.members(
            &Place::song(),
            b.project.as_object().unwrap(),
            o.project.as_object().unwrap(),
            t.project.as_object().unwrap(),
            &["kind", "tracks", "cues", "samples"],
        );

        let (placed_b, placed_o, placed_t) = self.moved_clips([&b, &o, &t])?;
        let ids = |s: &Tracks| s.ids().map(String::from).collect::<Vec<_>>();
        let (bi, oi, ti) = (ids(&b), ids(&o), ids(&t));
        let mut sequence = order(&bi, &oi, &ti);
        if self.take("/tracks") != Take::All {
            sequence = order(&bi, &oi, &bi);
            for id in &ti {
                if !sequence.contains(id) {
                    sequence.push(id.clone())
                }
            }
        } else if reordered(&bi, &oi, &ti) {
            let place = Place { key: "/tracks".into(), label: "Track order".into() };
            let common = |v: &[String]| json!(v.iter().filter(|i| bi.contains(i)).collect::<Vec<_>>());
            let side = self.settle(&place, Reason::Value, Some(&common(&bi)), Some(&common(&oi)), Some(&common(&ti)));
            match side {
                Side::Theirs => sequence = order(&oi, &oi, &ti),
                Side::Value(Value::Array(ids)) => {
                    let rank = |id: &String| ids.iter().position(|v| v == id.as_str()).unwrap_or(usize::MAX);
                    sequence.sort_by_key(rank);
                }
                _ => {}
            }
        }

        // First decide which tracks exist, because clips depend on it.
        let mut tracks: Vec<(String, Object)> = vec![];
        // A track that one side removed and the other kept: take all its clips
        // from the side that kept it.
        let mut kept: HashMap<String, usize> = HashMap::new();
        for id in &sequence {
            let (tb, to, tt) = (b.get(id), o.get(id), t.get(id));
            let named = to.or(tt).or(tb).unwrap();
            let place = Place::track(id, text(&named.2, "name"));
            let fields = |s: &Tracks, t: Option<&(String, String, Clip)>| t.map(|t| s.fields(&t.2));
            let take = self.take(&place.key);
            let result = match (tb, to, tt) {
                (_, None, None) => None,
                (_, Some(_), Some(_)) => {
                    let (fb, fo, ft) =
                        (fields(&b, tb).unwrap_or_default(), fields(&o, to).unwrap(), fields(&t, tt).unwrap());
                    Some(self.members(&place, &fb, &fo, &ft, &[]))
                }
                (None, Some(_), None) => fields(&o, to),
                (None, None, Some(_)) => (take == Take::All).then(|| fields(&t, tt)).flatten(),
                (Some(before), Some(mine), None) => {
                    let changed = self.track_changed((&b, before), (&o, mine), &placed_b, &placed_o)?;
                    if take != Take::All {
                        fields(&o, to)
                    } else if !changed {
                        None
                    } else {
                        match self.settle(&place, Reason::Removed, Some(&before.2), Some(&mine.2), None) {
                            Side::Theirs => None,
                            _ => {
                                kept.insert(id.clone(), 1);
                                fields(&o, to)
                            }
                        }
                    }
                }
                (Some(before), None, Some(mine)) => {
                    let changed = self.track_changed((&b, before), (&t, mine), &placed_b, &placed_t)?;
                    if take != Take::All || !changed {
                        None
                    } else {
                        match self.settle(&place, Reason::Removed, Some(&before.2), None, Some(&mine.2)) {
                            Side::Theirs | Side::Base => {
                                kept.insert(id.clone(), 2);
                                fields(&t, tt)
                            }
                            _ => None,
                        }
                    }
                }
            };
            if let Some(fields) = result {
                tracks.push((id.clone(), fields))
            }
        }
        let alive: HashSet<String> = tracks.iter().map(|(id, _)| id.clone()).collect();

        // Then place every clip that some side touched.
        let mut clips: HashMap<String, Vec<Clip>> = HashMap::new();
        let mut added: Vec<(usize, String, String)> = vec![];
        let all: BTreeSet<&String> = placed_b.keys().chain(placed_o.keys()).chain(placed_t.keys()).collect();
        for id in all {
            let (cb, co, ct) = (placed_b.get(id), placed_o.get(id), placed_t.get(id));
            let Some((track, clip)) = self.place_clip(id, [cb, co, ct], (&b, &o, &t), &kept, &alive)? else {
                continue;
            };
            let span =
                |c: Option<&(String, Clip)>| c.map(|(t, c)| (t.clone(), c["start"].clone(), c["length"].clone()));
            match (span(cb), span(co), span(ct)) {
                (b, o, t) if o != b && t == b => added.push((1, track.clone(), id.clone())),
                (b, o, t) if t != b && o == b => added.push((2, track.clone(), id.clone())),
                _ => {}
            }
            clips.entry(track).or_default().push(clip);
        }
        self.overlaps(&tracks, &mut clips, &added, (&placed_b, &placed_o))?;

        // Clips that every side stores identically never needed to be read.
        let settled = |id: &str| -> HashSet<String> {
            let (Some(b), Some(o), Some(t)) = (b.get(id), o.get(id), t.get(id)) else { return HashSet::new() };
            let (b, t): (HashSet<_>, HashSet<_>) = (strings(&b.2, "clips").collect(), strings(&t.2, "clips").collect());
            strings(&o.2, "clips").filter(|h| b.contains(h) && t.contains(h)).map(String::from).collect()
        };
        let mut lanes = HashMap::new();
        for (id, fields) in &tracks {
            let place = Place::track(id, fields.get("name").and_then(Value::as_str).unwrap_or_default());
            lanes.insert(id.clone(), self.lanes(&place, id, (&b, &o, &t), &kept)?);
        }

        // Rejected clips go, muted, to a track next to the original.
        for (track, original, clip) in std::mem::take(&mut self.alternates) {
            let Some(at) = tracks.iter().position(|(id, _)| *id == track) else { continue };
            let id = derived_id(&format!("alternates/{track}"));
            if !tracks.iter().any(|(t, _)| *t == id) {
                let mut fields = tracks[at].1.clone();
                let name: String = {
                    let name = fields.get("name").and_then(Value::as_str).unwrap_or_default();
                    let end = (0..=name.len().min(54)).rev().find(|i| name.is_char_boundary(*i)).unwrap_or(0);
                    format!("{} · alternates", &name[..end])
                };
                fields.insert("name".into(), name.into());
                for name in ["frozen", "inserts", "solo"] {
                    fields.remove(name);
                }
                fields.insert("solo".into(), false.into());
                tracks.insert(at + 1, (id.clone(), fields));
            }
            let mut copy = (*clip).clone();
            copy["id"] = derived_id(&format!("alternate/{original}/{}", store.put((*clip).clone()))).into();
            copy["muted"] = true.into();
            copy["group"] = original.into();
            copy.as_object_mut().unwrap().remove("link");
            clips.entry(id).or_default().push(Arc::new(copy));
        }

        let positions: HashMap<String, usize> = tracks.iter().enumerate().map(|(i, (id, _))| (id.clone(), i)).collect();
        let mut hashes = vec![];
        for (id, mut fields) in tracks {
            if let Some(routing) = fields.get_mut("routing") {
                reroute(routing, |id| positions.get(id.as_str()?).map(|i| (*i).into()))
            }
            // Keep our order, then add what is new by position in the song.
            let mut new: HashMap<String, Clip> =
                clips.remove(&id).unwrap_or_default().into_iter().map(|c| (text(&c, "id").to_owned(), c)).collect();
            let unread = settled(&id);
            let mut list = vec![];
            for side in [&o, &t] {
                for hash in side.get(&id).iter().flat_map(|t| strings(&t.2, "clips")) {
                    if unread.contains(hash) {
                        if !list.iter().any(|h| h == hash) {
                            list.push(hash.to_owned())
                        }
                    } else if let Some(clip) = new.remove(text(&*store.part(hash, "clip")?, "id")) {
                        list.push(store.put((*clip).clone()))
                    }
                }
            }
            let mut rest: Vec<_> = new.into_values().collect();
            rest.sort_by(|a, b| {
                number(a, "start").total_cmp(&number(b, "start")).then_with(|| text(a, "id").cmp(text(b, "id")))
            });
            list.extend(rest.into_iter().map(|c| store.put((*c).clone())));
            fields.insert("kind".into(), "track".into());
            fields.insert("id".into(), id.clone().into());
            fields.insert("clips".into(), json!(list));
            let lanes = lanes.remove(&id).unwrap_or_default();
            if !lanes.is_empty() {
                fields.insert("automation".into(), json!(lanes));
            }
            hashes.push(store.put(fields.into()));
        }
        project.insert("kind".into(), "project".into());
        project.insert("cues".into(), json!(self.cues(&b.project, &o.project, &t.project)?));
        project.insert("tracks".into(), json!(hashes));
        relist(store, project)
    }

    /// Clips that at least one side does not share with the others.
    fn moved_clips(&self, sides: [&Tracks; 3]) -> Result<(Placed, Placed, Placed)> {
        let mut counts: HashMap<(&str, &str), u8> = HashMap::new();
        for side in sides {
            for (id, _, track) in &side.all {
                for hash in strings(track, "clips") {
                    *counts.entry((id, hash)).or_default() += 1
                }
            }
        }
        self.store.warm(counts.iter().filter(|(_, n)| **n < 3).map(|((_, h), _)| *h))?;
        let read = |side: &Tracks| -> Result<Placed> {
            let mut placed = Placed::new();
            for (id, _, track) in &side.all {
                for hash in strings(track, "clips") {
                    if counts[&(id.as_str(), hash)] < 3 {
                        let clip = self.store.part(hash, "clip")?;
                        placed.insert(text(&clip, "id").into(), (id.clone(), clip));
                    }
                }
            }
            Ok(placed)
        };
        Ok((read(sides[0])?, read(sides[1])?, read(sides[2])?))
    }

    fn track_changed(
        &self,
        before: (&Tracks, &(String, String, Clip)),
        after: (&Tracks, &(String, String, Clip)),
        placed_before: &Placed,
        placed_after: &Placed,
    ) -> Result<bool> {
        let ((b, (id, _, old)), (a, (.., new))) = (before, after);
        if b.fields(old) != a.fields(new) || list(old, "automation") != list(new, "automation") {
            return Ok(true);
        }
        // A clip that only left does not make the rest worth keeping.
        Ok(placed_after
            .iter()
            .filter(|(_, (t, _))| t == id)
            .any(|(clip, (_, now))| placed_before.get(clip).is_none_or(|(t, then)| t != id || then != now)))
    }

    fn place_clip(
        &mut self,
        id: &str,
        clip: [Option<&(String, Clip)>; 3],
        songs: (&Tracks, &Tracks, &Tracks),
        kept: &HashMap<String, usize>,
        alive: &HashSet<String>,
    ) -> Result<Option<(String, Clip)>> {
        let [b, mut o, mut t] = clip;
        // The other side removed this whole track, and that was settled already.
        if let Some((track, _)) = o.filter(|(track, _)| t.is_none() && kept.get(track) == Some(&1)) {
            debug_assert!(alive.contains(track));
            t = b
        }
        if t.filter(|(track, _)| o.is_none() && kept.get(track) == Some(&2)).is_some() {
            o = b;
            if b.is_none() {
                return Ok(t.cloned());
            }
        }
        let Some((track, named)) = o.or(t).or(b) else { return Ok(None) };
        let name = [songs.1, songs.2, songs.0].iter().find_map(|s| s.get(track)).map(|t| text(&t.2, "name").to_owned());
        let place = Place::track(track, &name.unwrap_or_default()).clip(id, text(named, "name"));
        let same = |x: Option<&(String, Clip)>, y: Option<&(String, Clip)>| match (x, y) {
            (Some(x), Some(y)) => x.0 == y.0 && (Arc::ptr_eq(&x.1, &y.1) || x.1 == y.1),
            (None, None) => true,
            _ => false,
        };
        // A clip that moved can be named by any track it was on.
        let mut take = Take::None;
        for (track, _) in [b, o, t].into_iter().flatten() {
            match self.take(&format!("/tracks/{track}/clips/{id}")) {
                Take::All => take = Take::All,
                Take::Some if take == Take::None => take = Take::Some,
                _ => {}
            }
        }
        let result = if same(t, b) || same(t, o) || take == Take::None {
            o.cloned()
        } else if same(o, b) && take == Take::All {
            t.cloned()
        } else {
            match (o, t) {
                (Some((to, co)), Some((tt, ct))) => {
                    let base = b.map(|b| Value::from(b.0.clone()));
                    let track = if to == tt {
                        to.clone()
                    } else {
                        let at = place.join("track", "track");
                        self.current = Some((to.clone(), id.into(), ct.clone()));
                        let picked =
                            self.value(&at, "", base.as_ref(), Some(&to.clone().into()), Some(&tt.clone().into()));
                        self.current = None;
                        picked.and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| to.clone())
                    };
                    self.current = Some((track.clone(), id.into(), ct.clone()));
                    let empty = Object::new();
                    let cb = b.and_then(|b| b.1.as_object()).unwrap_or(&empty);
                    let merged = self.clip(&place, cb, co.as_object().unwrap(), ct.as_object().unwrap());
                    self.current = None;
                    Some((track, Arc::new(merged)))
                }
                (None, None) => None,
                // Only their track or their clip is wanted, and it needs both.
                _ if take == Take::Some => o.cloned(),
                (o, t) => {
                    let value = |c: Option<&(String, Clip)>| c.map(|c| (*c.1).clone());
                    match self.settle(&place, Reason::Removed, value(b).as_ref(), value(o).as_ref(), value(t).as_ref())
                    {
                        Side::Theirs => t.cloned(),
                        Side::Base => b.cloned(),
                        _ => o.cloned(),
                    }
                }
            }
        };
        // If the chosen track is gone, the clip stays where we had it.
        Ok(match result {
            Some((track, _)) if !alive.contains(&track) => o.filter(|(t, _)| alive.contains(t)).cloned(),
            result => result,
        })
    }

    fn clip(&mut self, place: &Place, b: &Object, o: &Object, t: &Object) -> Value {
        let mut merged = self.members(place, b, o, t, &["kind", "id", "order"]);
        merged.entry("notes").or_insert_with(|| json!([]));
        if merged.get("notes") == t.get("notes") && merged.get("notes") != o.get("notes") {
            match t.get("order") {
                Some(order) => merged.insert("order".into(), order.clone()),
                None => merged.remove("order"),
            };
        } else if merged.get("notes") != o.get("notes") {
            merged.remove("order");
        }
        let mut merged = Value::Object(merged);
        // One side may have trimmed the clip while the other added a late note.
        let length = number(&merged, "length");
        let late = |v: &Value| v[1].as_f64().unwrap_or(0.) >= length;
        if list(&merged, "notes").iter().any(late) {
            let place = place.field("length");
            let known = self.conflicts.iter().any(|c| c.key == place.key);
            let (lo, lt) = (o.get("length"), t.get("length"));
            let picked = if known { None } else { self.pick(&place, Reason::Value, b.get("length"), lo, lt) };
            if let Some(v) = picked {
                merged["length"] = v
            }
            let length = number(&merged, "length");
            let notes = merged["notes"].as_array_mut().unwrap();
            let count = notes.len();
            notes.retain(|v| v[1].as_f64().unwrap_or(0.) < length);
            if notes.len() != count {
                merged.as_object_mut().unwrap().remove("order");
            }
        }
        merged
    }

    fn lanes(
        &mut self,
        place: &Place,
        track: &str,
        songs: (&Tracks, &Tracks, &Tracks),
        kept: &HashMap<String, usize>,
    ) -> Result<Vec<String>> {
        let hashes = |s: &Tracks| -> Vec<String> {
            s.get(track).iter().flat_map(|t| strings(&t.2, "automation")).map(String::from).collect()
        };
        let (b, o, t) = (hashes(songs.0), hashes(songs.1), hashes(songs.2));
        if t == b || t == o || songs.2.get(track).is_none() || kept.get(track) == Some(&1) {
            return Ok(o);
        }
        if songs.1.get(track).is_none() || kept.get(track) == Some(&2) {
            return Ok(t);
        }
        // A track has one lane for each target, so the target identifies it.
        let read = |all: &[String]| -> Result<Vec<(String, Value)>> {
            all.iter()
                .map(|h| self.store.part(h, "lane").map(|l| (keys::target_name(&l["target"]), (*l).clone())))
                .collect()
        };
        let (b, o, t) = (read(&b)?, read(&o)?, read(&t)?);
        let ids = |all: &[(String, Value)]| all.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let mut merged = vec![];
        for name in order(&ids(&b), &ids(&o), &ids(&t)) {
            let find = |all: &[(String, Value)]| all.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone());
            let (b, o, mut t) = (find(&b), find(&o), find(&t));
            if let (Some(o), Some(t)) = (&o, &mut t) {
                t["id"] = o["id"].clone()
            }
            let place = place.join("automation", "").join(&name, &format!("{} automation", name.replace('_', " ")));
            if let Some(v) = self.value(&place, "", b.as_ref(), o.as_ref(), t.as_ref())
                && !list(&v, "points").is_empty()
            {
                merged.push(self.store.put(v))
            }
        }
        Ok(merged)
    }

    /// Clips that the two sides put in the same place.
    fn overlaps(
        &mut self,
        tracks: &[(String, Object)],
        clips: &mut HashMap<String, Vec<Clip>>,
        added: &[(usize, String, String)],
        (base, ours): (&Placed, &Placed),
    ) -> Result<()> {
        for (track, fields) in tracks {
            let side = |n: usize| added.iter().filter(move |(s, t, _)| *s == n && t == track).map(|(.., id)| id);
            for theirs in side(2) {
                let all = clips.entry(track.clone()).or_default();
                let find = |all: &[Clip], id: &str| all.iter().find(|c| text(c, "id") == id).cloned();
                let Some(clip) = find(all, theirs) else { continue };
                let heard = |c: &Clip| c["muted"] != true;
                let end = |c: &Clip| number(c, "start") + number(c, "length");
                let mine: Vec<Clip> = side(1)
                    .filter_map(|id| find(all, id))
                    .filter(|c| {
                        heard(c)
                            && heard(&clip)
                            && number(c, "start") + 1e-6 < end(&clip)
                            && number(&clip, "start") + 1e-6 < end(c)
                    })
                    .collect();
                if mine.is_empty() {
                    continue;
                }
                let name = fields.get("name").and_then(Value::as_str).unwrap_or_default();
                let place = Place::track(track, name).clip(theirs, text(&clip, "name")).join("overlap", "overlap");
                let shown = Value::Array(mine.iter().map(|c| brief(c)).collect());
                let settled = self.settle(&place, Reason::Overlap, None, Some(&shown), Some(&clip));
                let restore = |id: &str, all: &mut Vec<Clip>, from: &Placed| {
                    all.retain(|c| text(c, "id") != id);
                    if let Some((t, c)) = from.get(id)
                        && t == track
                    {
                        all.push(c.clone())
                    }
                };
                let all = clips.get_mut(track).unwrap();
                match settled {
                    Side::Theirs => mine.iter().for_each(|c| restore(text(c, "id"), all, base)),
                    Side::Ours => restore(theirs, all, ours),
                    Side::Both => {
                        restore(theirs, all, ours);
                        self.alternates.push((track.clone(), theirs.clone(), clip))
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn cues(&mut self, b: &Value, o: &Value, t: &Value) -> Result<Vec<String>> {
        let hashes = |v: &Value| strings(v, "cues").map(String::from).collect::<Vec<_>>();
        let (hb, ho, ht) = (hashes(b), hashes(o), hashes(t));
        if ht == hb || ht == ho {
            return Ok(ho);
        }
        let store = self.store;
        store.warm(hb.iter().chain(&ho).chain(&ht).map(String::as_str))?;
        let read = |all: &[String]| -> Result<Vec<(String, Clip)>> {
            all.iter().map(|h| store.part(h, "cue").map(|c| (text(&c, "id").to_owned(), c))).collect()
        };
        let (b, o, t) = (read(&hb)?, read(&ho)?, read(&ht)?);
        let ids = |all: &[(String, Clip)]| all.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let map = |all: Vec<(String, Clip)>| all.into_iter().collect::<HashMap<_, _>>();
        let sequence = order(&ids(&b), &ids(&o), &ids(&t));
        let (b, o, t) = (map(b), map(o), map(t));
        let mut merged = vec![];
        for id in sequence {
            let (b, o, t) = (b.get(&id), o.get(&id), t.get(&id));
            let Some(any) = o.or(t).or(b) else { continue };
            let value = self.value(&Place::cue(&id, any), "", b.map(|v| &**v), o.map(|v| &**v), t.map(|v| &**v));
            if let Some(v) = value {
                merged.push(store.put(v))
            }
        }
        Ok(merged)
    }
}

/// List the recordings a song uses by first use, as Vibe does, and store it.
pub fn relist(store: &Store, mut project: Object) -> Result<String> {
    let project_value = Value::Object(project.clone());
    let tracks = strings(&project_value, "tracks").map(|h| store.part(h, "track")).collect::<Result<Vec<_>>>()?;
    let recorded = |t: &Value| text(t, "sound") == "audio" || t.get("sampler").is_some() || t.get("frozen").is_some();
    store.warm(tracks.iter().filter(|t| recorded(t)).flat_map(|t| strings(t, "clips")))?;
    let mut samples: Vec<String> = vec![];
    let mut add = |all: Vec<String>| {
        for hash in all {
            if !samples.contains(&hash) {
                samples.push(hash)
            }
        }
    };
    // The same recording twice is one recording, so no positions are needed.
    fn unindex(value: &mut Value) -> bool {
        match value {
            Value::Object(map) => {
                let found = map.remove("sample_index").is_some();
                map.values_mut().fold(found, |f, v| unindex(v) || f)
            }
            // Visit every item, even after one was found.
            Value::Array(items) => items.iter_mut().filter_map(|v| unindex(v).then_some(())).count() > 0,
            _ => false,
        }
    }
    let mut hashes = vec![];
    for (track, hash) in tracks.iter().zip(strings(&project_value, "tracks")) {
        if !recorded(track) {
            hashes.push(hash.to_owned());
            continue;
        }
        let mut changed = false;
        let mut clips = vec![];
        for hash in strings(track, "clips") {
            let clip = store.part(hash, "clip")?;
            add(song::sample_hashes(&clip));
            if clip.get("sample_index").is_some() || clip.get("takes").is_some() {
                let mut copy = (*clip).clone();
                if unindex(&mut copy) {
                    changed = true;
                    clips.push(store.put(copy));
                    continue;
                }
            }
            clips.push(hash.to_owned());
        }
        add(song::sample_hashes(track));
        let mut copy = (**track).clone();
        copy["clips"] = json!(clips);
        changed |= unindex(&mut copy);
        hashes.push(if changed { store.put(copy) } else { hash.to_owned() });
    }
    project.insert("tracks".into(), json!(hashes));
    project.insert("samples".into(), json!(samples));
    Ok(store.put(project.into()))
}

/// Whether both sides moved the shared items, and differently.
fn reordered(base: &[String], ours: &[String], theirs: &[String]) -> bool {
    let all: HashSet<_> = [ours, theirs].iter().flat_map(|s| s.iter()).collect();
    let shared: Vec<_> = base.iter().filter(|i| all.contains(i) && ours.contains(i) && theirs.contains(i)).collect();
    let common = |side: &[String]| side.iter().filter(|i| shared.contains(i)).cloned().collect::<Vec<_>>();
    let base: Vec<_> = shared.iter().map(|i| (*i).clone()).collect();
    let (o, t) = (common(ours), common(theirs));
    o != base && t != base && o != t
}

/// One order for the items of three lists. Ours leads unless only theirs moved
/// something. A new item follows the item it followed on its own side.
fn order(base: &[String], ours: &[String], theirs: &[String]) -> Vec<String> {
    let common = |side: &[String], a: &[String], b: &[String]| -> Vec<String> {
        side.iter().filter(|i| a.contains(i) && b.contains(i)).cloned().collect()
    };
    let moved_only_by_them = common(ours, base, theirs) == common(base, ours, theirs);
    let (lead, follow) = if moved_only_by_them { (theirs, ours) } else { (ours, theirs) };
    let mut merged = lead.to_vec();
    let mut place = |side: &[String]| {
        for (i, item) in side.iter().enumerate() {
            if !merged.contains(item) {
                let after = side[..i].iter().rev().find_map(|p| merged.iter().position(|m| m == p));
                merged.insert(after.map_or(0, |a| a + 1), item.clone())
            }
        }
    };
    place(follow);
    place(base);
    merged
}
