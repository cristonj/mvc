//! Change keys: paths such as `/tracks/ID/clips/ID/notes/60@4.0/velocity`.
//!
//! People may write names instead: `Velvet keys/Hook/notes`.
use crate::{
    error::{fail, need},
    json::{self, Object, list, strings, text},
    store::Store,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn pitch_name(pitch: u64) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[pitch as usize % 12], pitch as i64 / 12 - 1)
}

/// A MIDI number or a name such as `C#4` or `Bb3`. C4 is 60.
pub fn parse_pitch(text: &str) -> Option<u8> {
    if let Ok(n) = text.parse::<u8>() {
        return (n < 128).then_some(n);
    }
    let mut rest = text.chars();
    let step = match rest.next()?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = rest.as_str();
    let octave = rest.trim_start_matches(['#', 'b']);
    let shift: i32 = rest[..rest.len() - octave.len()].chars().map(|c| if c == '#' { 1 } else { -1 }).sum();
    let pitch = (octave.parse::<i32>().ok()?.checked_add(1)?).checked_mul(12)? + step + shift;
    u8::try_from(pitch).ok().filter(|p| *p < 128)
}

/// Numbers without a pointless `.0`, for people.
pub fn plain(v: f64) -> String {
    let rounded = (v * 1000.).round() / 1000.;
    if rounded == rounded.trunc() { format!("{rounded:.0}") } else { rounded.to_string() }
}

pub fn escape(part: &str) -> String {
    part.replace('~', "~0").replace('/', "~1")
}
pub fn split(key: &str) -> Vec<String> {
    key.split('/').filter(|p| !p.is_empty()).map(|p| p.replace("~1", "/").replace("~0", "~")).collect()
}
/// Whether `key` is `prefix` or lies inside it.
pub fn covers(prefix: &str, key: &str) -> bool {
    key.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A place in a song, for machines and for people.
#[derive(Clone, Debug)]
pub struct Place {
    pub key: String,
    pub label: String,
}
impl Place {
    pub fn song() -> Self {
        Self { key: String::new(), label: String::new() }
    }
    pub fn join(&self, part: &str, label: &str) -> Self {
        Self {
            key: format!("{}/{}", self.key, escape(part)),
            label: match (self.label.as_str(), label) {
                ("", l) => l.to_owned(),
                (own, "") => own.to_owned(),
                (own, l) => format!("{own} / {l}"),
            },
        }
    }
    pub fn field(&self, name: &str) -> Self {
        self.join(name, &field_label(name))
    }
    pub fn track(id: &str, name: &str) -> Self {
        Self { key: format!("/tracks/{id}"), label: titled(name, "Untitled track") }
    }
    pub fn clip(&self, id: &str, name: &str) -> Self {
        let label = titled(name, "Untitled clip");
        Self { key: format!("{}/clips/{id}", self.key), label: format!("{} / {label}", self.label) }
    }
    pub fn cue(id: &str, cue: &Value) -> Self {
        let kind = if cue["lyric"] == true { "Lyric" } else { "Marker" };
        let words: String = text(cue, "text").chars().take(40).collect();
        Self { key: format!("/cues/{id}"), label: format!("{kind} {words:?}") }
    }
}
fn titled(name: &str, empty: &str) -> String {
    if name.trim().is_empty() { empty.into() } else { name.into() }
}
fn field_label(name: &str) -> String {
    match name {
        "volume_db" => "volume",
        "master_db" => "master level",
        "bpm" => "tempo",
        "meter" => "time signature",
        "tempo" => "tempo change",
        "keys" => "key change",
        "gain_db" => "gain",
        "fx" => "effects",
        "master_fx" => "master effects",
        "clips" | "notes" | "tracks" | "cues" | "points" | "inserts" | "settings" => "",
        other => return other.replace('_', " "),
    }
    .into()
}

/// The identity of an item in a list, and how to say it. Lists without one,
/// such as time signatures, are compared as a whole.
pub fn element(list: &str, item: &Value) -> Option<(String, String)> {
    let at = |name: &str| {
        let v = item.get(name)?;
        Some((v.to_string(), format!("beat {}", plain(v.as_f64()?))))
    };
    match list {
        "tempo" | "keys" | "points" | "markers" => at("beat"),
        "words" => at("start"),
        "controls" => {
            let (beat, label) = at("beat")?;
            let control = control_name(item.get("control")?);
            Some((format!("{control}@{beat}"), format!("{} at {label}", control.replace('_', " "))))
        }
        "inserts" => Some((text(item, "id").into(), text(item, "name").into())),
        "grooves" => Some((text(item, "name").into(), text(item, "name").into())),
        "keyswitches" => Some((text(item, "articulation").into(), text(item, "articulation").into())),
        "settings" => Some((item.get(0)?.to_string(), format!("parameter {}", item.get(0)?))),
        "notes" => {
            let (pitch, start) = (item.get(0)?, item.get(1)?);
            let label = format!("{} at beat {}", pitch_name(pitch.as_u64()?), plain(start.as_f64()?));
            Some((format!("{pitch}@{start}"), label))
        }
        _ => None,
    }
}
fn control_name(control: &Value) -> String {
    match control.as_str() {
        Some(name) => name.into(),
        None => control.as_object().into_iter().flatten().map(|(k, v)| format!("{k}{v}")).collect(),
    }
}
/// The name of an automation lane's target, which identifies it in a track.
pub fn target_name(target: &Value) -> String {
    match target.as_str() {
        Some(name) => name.into(),
        None => {
            let parts = |v: &Value| match v {
                Value::Array(a) => a.iter().map(|v| v.to_string().replace('"', "")).collect::<Vec<_>>().join(":"),
                v => v.to_string(),
            };
            target.as_object().into_iter().flatten().map(|(k, v)| format!("{k}:{}", parts(v))).collect()
        }
    }
}

/// Items by identity. A repeated identity gets `#2`, `#3` and so on.
pub fn keyed<'a>(name: &str, items: &'a [Value]) -> Option<Vec<(String, String, &'a Value)>> {
    let mut counts = std::collections::HashMap::new();
    items
        .iter()
        .map(|item| {
            let (mut key, label) = element(name, item)?;
            let count = counts.entry(key.clone()).or_insert(0);
            *count += 1;
            if *count > 1 {
                key = format!("{key}#{count}")
            }
            Some((key, label, item))
        })
        .collect()
}
pub fn is_keyed(list: &str) -> bool {
    matches!(
        list,
        "tempo"
            | "keys"
            | "points"
            | "markers"
            | "words"
            | "controls"
            | "inserts"
            | "grooves"
            | "keyswitches"
            | "settings"
            | "notes"
    )
}

/// A project's tracks with their IDs, in order.
pub struct Tracks {
    pub project: Arc<Value>,
    pub all: Vec<(String, String, Arc<Value>)>,
}
impl Tracks {
    pub fn read(store: &Store, root: &str) -> Result<Self> {
        let project = store.part(root, "project")?;
        store.warm(strings(&project, "tracks"))?;
        let all = strings(&project, "tracks")
            .map(|h| store.part(h, "track").map(|t| (text(&t, "id").to_owned(), h.to_owned(), t)))
            .collect::<Result<_>>()?;
        Ok(Self { project, all })
    }
    pub fn empty() -> Self {
        Self { project: Arc::new(json!({"kind": "project"})), all: vec![] }
    }
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.all.iter().map(|(id, ..)| id.as_str())
    }
    pub fn get(&self, id: &str) -> Option<&(String, String, Arc<Value>)> {
        self.all.iter().find(|(i, ..)| i == id)
    }
    /// A track's own members, without its clips and lanes, and with routing by
    /// ID instead of position.
    pub fn fields(&self, track: &Value) -> Object {
        let mut map: Object = track
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !matches!(k.as_str(), "clips" | "automation" | "kind" | "id"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(routing) = map.get_mut("routing") {
            reroute(routing, |i| i.as_u64().and_then(|i| self.all.get(i as usize)).map(|t| t.0.clone().into()))
        }
        map
    }
}
/// Replace every track a routing refers to.
pub fn reroute(routing: &mut Value, to: impl Fn(&Value) -> Option<Value>) {
    let mut change = |v: &mut Value| {
        if !v.is_null() {
            *v = to(v).unwrap_or(Value::Null)
        }
    };
    for name in ["output", "duck"] {
        routing.get_mut(name).map(&mut change);
    }
    for send in routing.get_mut("sends").and_then(Value::as_array_mut).into_iter().flatten() {
        send.get_mut(0).map(&mut change);
    }
}
pub fn has_routes(track: &Value) -> bool {
    track.get("routing").is_some_and(|r| {
        ["output", "duck"].iter().any(|n| r.get(*n).is_some_and(|v| !v.is_null()))
            || list(r, "sends").iter().any(|s| s.get(0).is_some_and(|v| !v.is_null()))
    })
}

const SONG_FIELDS: [&str; 14] = [
    "name",
    "key",
    "bpm",
    "swing",
    "repeat",
    "loop_start",
    "loop_end",
    "master_db",
    "meter",
    "tempo",
    "keys",
    "master_fx",
    "grooves",
    "cues",
];
const TRACK_FIELDS: [&str; 24] = [
    "name",
    "sound",
    "volume_db",
    "pan",
    "mute",
    "solo",
    "cutoff",
    "drive",
    "delay",
    "space",
    "bus",
    "routing",
    "inserts",
    "fx",
    "sampler",
    "frozen",
    "disabled",
    "swing",
    "folder",
    "keyswitches",
    "tint",
    "strip_color",
    "automation",
    "clips",
];

/// Turn what a person typed into a key, using the names in these songs.
pub fn resolve(store: &Store, roots: &[&str], typed: &str) -> Result<String> {
    let mut parts = split(typed);
    need!(!parts.is_empty(), Usage, "Name something in the song, such as \"Velvet keys/Hook\" or bpm");
    if parts[0] == "tracks" {
        parts.remove(0);
        if parts.is_empty() {
            return Ok("/tracks".into());
        }
    } else if SONG_FIELDS.contains(&parts[0].as_str()) || parts[0].starts_with("x-") {
        if parts[0] == "cues" && parts.len() > 1 {
            let mut found = vec![];
            for root in roots {
                for hash in strings(&*store.part(root, "project")?, "cues") {
                    let cue = store.part(hash, "cue")?;
                    found.push((text(&cue, "id").to_owned(), text(&cue, "text").to_owned()));
                }
            }
            parts[1] = pick(&found, &parts[1], "cue")?;
        }
        return Ok(join(&parts));
    }
    let songs = roots.iter().map(|r| Tracks::read(store, r)).collect::<Result<Vec<_>>>()?;
    let found: Vec<_> =
        songs.iter().flat_map(|s| s.all.iter().map(|(id, _, t)| (id.clone(), text(t, "name").to_owned()))).collect();
    let track = pick(&found, &parts[0], "track")?;
    let mut key = vec!["tracks".to_owned(), track.clone()];
    let mut rest = parts.split_off(1);
    if rest.first().is_some_and(|p| p == "clips") && rest.len() > 1
        || rest.first().is_some_and(|p| !TRACK_FIELDS.contains(&p.as_str()) && !p.starts_with("x-"))
    {
        if rest[0] == "clips" {
            rest.remove(0);
        }
        let mut found = vec![];
        for (_, _, t) in songs.iter().filter_map(|s| s.get(&track)) {
            store.warm(strings(t, "clips"))?;
            for hash in strings(t, "clips") {
                let clip = store.part(hash, "clip")?;
                found.push((text(&clip, "id").to_owned(), text(&clip, "name").to_owned()));
            }
        }
        rest[0] = pick(&found, &rest[0], "clip")?;
        key.push("clips".into());
    }
    key.extend(rest);
    // Accept `C4@0` for `60@0.0`.
    if key.len() > 5
        && key[4] == "notes"
        && let Some((pitch, start)) = key[5].split_once('@')
        && let (Some(pitch), Ok(start)) = (parse_pitch(pitch), start.parse::<f64>())
    {
        key[5] = format!("{pitch}@{}", Value::from(start))
    }
    Ok(join(&key))
}
fn join(parts: &[String]) -> String {
    parts.iter().map(|p| format!("/{}", escape(p))).collect()
}
fn pick(found: &[(String, String)], typed: &str, kind: &str) -> Result<String> {
    if let Some((id, _)) = found.iter().find(|(id, _)| id == typed) {
        return Ok(id.clone());
    }
    for test in [
        &(|_: &str, name: &str| name == typed) as &dyn Fn(&str, &str) -> bool,
        &|_, name| name.to_lowercase() == typed.to_lowercase(),
        &|id, _| typed.len() >= 4 && json::is_hex(typed, typed.len()) && id.starts_with(typed),
    ] {
        let ids: std::collections::BTreeSet<_> =
            found.iter().filter(|(id, name)| test(id, name)).map(|(id, _)| id).collect();
        match ids.len() {
            0 => {}
            1 => return Ok(ids.into_iter().next().unwrap().clone()),
            _ => {
                let ids: Vec<_> = ids.into_iter().map(String::as_str).collect();
                fail!(Usage, "More than one {kind} is called {typed:?}. Use an ID: {}", ids.join(", "))
            }
        }
    }
    let mut names: Vec<_> = found.iter().map(|(_, n)| format!("{n:?}")).collect();
    names.dedup();
    names.truncate(12);
    let known = if names.is_empty() { "There are none".to_owned() } else { format!("There is {}", names.join(", ")) };
    fail!(NotFound, "No {kind} {typed:?}. {known}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitches() {
        for (name, pitch) in [("C4", 60), ("c#4", 61), ("Bb3", 58), ("A0", 21), ("G9", 127), ("60", 60)] {
            assert_eq!(parse_pitch(name), Some(pitch), "{name}");
        }
        assert_eq!(pitch_name(60), "C4");
        assert!(["H1", "C", "G#9", "128", "C-2"].iter().all(|n| parse_pitch(n).is_none()));
    }
    #[test]
    fn parts_with_slashes_survive() {
        let place = Place::song().join("a/b~c", "");
        assert_eq!(split(&place.key), ["a/b~c"]);
        assert!(covers("/tracks/1", "/tracks/1/clips"));
        assert!(!covers("/tracks/1", "/tracks/12"));
    }
}
