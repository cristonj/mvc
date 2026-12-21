//! Edits to a song in its nested form, by key.
use crate::{
    error::{fail, need},
    json::{self, list, number, text},
    keys::{self, element, is_keyed, parse_pitch},
    store::Store,
    workspace::Workspace,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::Path;

/// Position of a list item named by one part of a key.
fn position(list_name: &str, items: &[Value], part: &str) -> Option<usize> {
    match list_name {
        "tracks" | "clips" | "cues" => items.iter().position(|v| text(v, "id") == part),
        "automation" => items.iter().position(|v| keys::target_name(&v["target"]) == part || text(v, "id") == part),
        name if is_keyed(name) => {
            keys::keyed(name, items)?.iter().position(|(k, ..)| k == part).or_else(|| {
                // Accept 4 for 4.0.
                let typed: f64 = part.parse().ok()?;
                items.iter().position(|v| element(name, v).and_then(|(k, _)| k.parse().ok()) == Some(typed))
            })
        }
        _ => part.parse().ok().filter(|i| *i < items.len()),
    }
}
fn note_field(name: &str) -> Option<usize> {
    ["pitch", "start", "duration", "velocity", "expression"].iter().position(|n| *n == name)
}

/// The value at a key.
pub fn get<'a>(song: &'a Value, key: &str) -> Result<&'a Value> {
    let parts = keys::split(key);
    let mut at = song;
    let mut name = "";
    for (i, part) in parts.iter().enumerate() {
        let next = match at {
            Value::Array(row) if i > 0 && parts.get(i.wrapping_sub(2)).is_some_and(|p| p == "notes") => {
                note_field(part).and_then(|n| row.get(n))
            }
            Value::Array(items) => position(name, items, part).map(|n| &items[n]),
            v => v.get(part.as_str()),
        };
        let Some(next) = next else { fail!(NotFound, "Nothing at {key}") };
        at = next;
        name = part;
    }
    Ok(at)
}
fn get_mut<'a>(song: &'a mut Value, parts: &[String]) -> Result<&'a mut Value> {
    let mut at = song;
    let mut name = "";
    for part in parts {
        let next = match at {
            Value::Array(items) => match position(name, items, part) {
                Some(n) => items.get_mut(n),
                None => None,
            },
            v => v.get_mut(part.as_str()),
        };
        let Some(next) = next else { fail!(NotFound, "Nothing at /{}", parts.join("/")) };
        at = next;
        name = part;
    }
    Ok(at)
}

/// Set a value. Routing accepts a track's name or ID.
pub fn set(song: &mut Value, key: &str, mut value: Value) -> Result<()> {
    let parts = keys::split(key);
    let Some((last, before)) = parts.split_last() else { fail!(Usage, "Name something to set") };
    need!(last != "id" && last != "kind", Refused, "An ID stays with its item for good");
    need!(
        !matches!(parts.as_slice(), [one] if one == "tracks" || one == "cues" || one == "samples"),
        Usage,
        "Set one item at a time, and use mvc add and mvc rm for whole items"
    );
    let routing = before.last().is_some_and(|p| p == "routing");
    if routing && let Some(name) = value.as_str() {
        let index = list(song, "tracks").iter().position(|t| text(t, "name") == name || text(t, "id") == name);
        let Some(index) = index else { fail!(NotFound, "No track {name:?}") };
        value = index.into()
    }
    let place = get_mut(song, before)?;
    match place {
        Value::Object(map) => {
            if value.is_null() && !map.get(last).is_some_and(Value::is_null) && last != "sample" {
                map.remove(last);
            } else {
                map.insert(last.clone(), value);
            }
        }
        Value::Array(items) => {
            let name = before.last().map(String::as_str).unwrap_or_default();
            // A note is a row, and its members have names in keys.
            let row = before.len().checked_sub(2).and_then(|i| before.get(i)).is_some_and(|p| p == "notes");
            if row {
                let Some(field) = note_field(last) else { fail!(NotFound, "Notes have no {last}") };
                match items.get_mut(field) {
                    Some(slot) => *slot = value,
                    None => items.push(value),
                }
            } else {
                let Some(i) = position(name, items, last) else { fail!(NotFound, "Nothing at {key}") };
                items[i] = value
            }
        }
        _ => fail!(NotFound, "Nothing at {key}"),
    }
    Ok(())
}

pub fn remove(song: &mut Value, key: &str) -> Result<()> {
    let parts = keys::split(key);
    let Some((last, before)) = parts.split_last() else { fail!(Usage, "Name something to remove") };
    if before == ["tracks"] {
        return remove_track(song, last);
    }
    let name = before.last().cloned().unwrap_or_default();
    match get_mut(song, before)? {
        Value::Object(map) => need!(map.remove(last).is_some(), NotFound, "Nothing at {key}"),
        Value::Array(items) => match position(&name, items, last) {
            Some(i) => drop(items.remove(i)),
            None => fail!(NotFound, "Nothing at {key}"),
        },
        _ => fail!(NotFound, "Nothing at {key}"),
    }
    Ok(())
}
/// Remove a track and keep every routing pointed at the same tracks.
fn remove_track(song: &mut Value, id: &str) -> Result<()> {
    let tracks = song["tracks"].as_array_mut().context("The song has no tracks")?;
    let Some(gone) = tracks.iter().position(|t| text(t, "id") == id) else { fail!(NotFound, "No track {id}") };
    tracks.remove(gone);
    for track in tracks {
        if let Some(routing) = track.get_mut("routing") {
            keys::reroute(routing, |i| match i.as_u64()? as usize {
                i if i == gone => None,
                i if i > gone => Some((i - 1).into()),
                i => Some(i.into()),
            })
        }
    }
    Ok(())
}

/// Put a track at a position and keep every routing pointed at the same tracks.
pub fn move_track(song: &mut Value, id: &str, to: usize) -> Result<()> {
    let tracks = song["tracks"].as_array_mut().context("The song has no tracks")?;
    let before: Vec<String> = tracks.iter().map(|t| text(t, "id").to_owned()).collect();
    let Some(from) = before.iter().position(|t| t == id) else { fail!(NotFound, "No track {id}") };
    let track = tracks.remove(from);
    tracks.insert(to.min(tracks.len()), track);
    let after: Vec<String> = tracks.iter().map(|t| text(t, "id").to_owned()).collect();
    for track in tracks {
        if let Some(routing) = track.get_mut("routing") {
            keys::reroute(routing, |i| {
                let id = before.get(i.as_u64()? as usize)?;
                after.iter().position(|t| t == id).map(Into::into)
            })
        }
    }
    Ok(())
}

fn push(song: &mut Value, key: &str, name: &str, item: Value) -> Result<()> {
    let place = get_mut(song, &keys::split(key))?;
    let list = place.as_object_mut().context("Not an item")?.entry(name).or_insert_with(|| json!([]));
    list.as_array_mut().context("Not a list")?.push(item);
    Ok(())
}

pub fn add_track(song: &mut Value, name: &str, sound: &str, bus: bool) -> Result<String> {
    let id = json::new_id();
    push(
        song,
        "",
        "tracks",
        json!({
            "id": id, "name": name, "sound": sound, "clips": [], "automation": [], "bus": bus,
            "volume_db": -6.0, "pan": 0.0, "mute": false, "solo": false, "cutoff": 20000.0,
            "drive": 0.0, "delay": 0.0, "space": 0.0,
        }),
    )?;
    Ok(format!("/tracks/{id}"))
}

pub struct NewClip<'a> {
    pub name: &'a str,
    pub start: f64,
    pub length: f64,
    pub notes: Vec<Value>,
    pub sample: Option<String>,
}

pub fn add_clip(song: &mut Value, track: &str, clip: NewClip) -> Result<String> {
    let id = json::new_id();
    let mut value = json!({
        "id": id, "name": clip.name, "start": clip.start, "length": clip.length, "notes": clip.notes,
    });
    if let Some(sample) = clip.sample {
        value["sample"] = sample.clone().into();
        let samples = song["samples"].as_array_mut().context("The song has no recordings list")?;
        if !samples.iter().any(|s| s == sample.as_str()) {
            samples.push(sample.into())
        }
    }
    push(song, track, "clips", value)?;
    Ok(format!("{track}/clips/{id}"))
}

/// Notes as people write them: `C4 0 1 0.8`, as pitch, start, length and
/// velocity. Velocity may be left out.
pub fn parse_note(typed: &str) -> Result<Value> {
    if typed.trim_start().starts_with('[') {
        return json::parse(typed.as_bytes());
    }
    let parts: Vec<&str> = typed.split([' ', ',', ':']).filter(|p| !p.is_empty()).collect();
    let numbers: Option<Vec<f64>> = parts.iter().skip(1).map(|p| p.parse().ok()).collect();
    match (parts.first().and_then(|p| parse_pitch(p)), numbers.as_deref()) {
        (Some(pitch), Some([start, length])) => Ok(json!([pitch, start, length, 0.8])),
        (Some(pitch), Some([start, length, velocity])) => Ok(json!([pitch, start, length, velocity])),
        _ => fail!(Usage, "Write a note as PITCH START LENGTH [VELOCITY], such as \"C4 0 1 0.8\", not {typed:?}"),
    }
}
pub fn add_notes(song: &mut Value, clip: &str, notes: Vec<Value>) -> Result<()> {
    let place = get_mut(song, &keys::split(clip))?;
    let Some(rows) = place.get_mut("notes").and_then(Value::as_array_mut) else {
        fail!(NotFound, "{clip} is not a clip")
    };
    rows.extend(notes);
    // New rows go in place. The old stored order no longer describes them.
    rows.sort_by(|a, b| {
        let at = |v: &Value| (v[1].as_f64().unwrap_or(0.), v[0].as_u64().unwrap_or(0));
        at(a).partial_cmp(&at(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    place.as_object_mut().unwrap().remove("order");
    Ok(())
}
pub fn add_point(
    song: &mut Value,
    track: &str,
    target: &str,
    beat: f64,
    value: f64,
    curve: Option<&str>,
) -> Result<String> {
    let lanes = get_mut(song, &keys::split(track))?
        .as_object_mut()
        .context("Not a track")?
        .entry("automation")
        .or_insert_with(|| json!([]));
    let lanes = lanes.as_array_mut().context("Not a list")?;
    let target: Value = serde_json::from_str(target).ok().filter(Value::is_object).unwrap_or_else(|| target.into());
    let name = keys::target_name(&target);
    let index = lanes.iter().position(|l| l["target"] == target).unwrap_or_else(|| {
        lanes.push(json!({"id": json::new_id(), "target": target, "points": []}));
        lanes.len() - 1
    });
    let points = lanes[index]["points"].as_array_mut().context("Not a lane")?;
    points.retain(|p| number(p, "beat") != beat);
    let mut point = json!({"beat": beat, "value": value});
    if let Some(curve) = curve {
        point["curve"] = curve.into()
    }
    points.push(point);
    points.sort_by(|a, b| number(a, "beat").total_cmp(&number(b, "beat")));
    Ok(format!("{track}/automation/{}", keys::escape(&name)))
}
pub fn add_cue(song: &mut Value, words: &str, start: f64, lyric: bool) -> Result<String> {
    let id = json::new_id();
    push(song, "", "cues", json!({"id": id, "start": start, "text": words, "lyric": lyric}))?;
    let cues = song["cues"].as_array_mut().unwrap();
    cues.sort_by(|a, b| number(a, "start").total_cmp(&number(b, "start")));
    Ok(format!("/cues/{id}"))
}
pub fn move_clip(song: &mut Value, key: &str, track: Option<&str>, start: Option<f64>) -> Result<String> {
    let parts = keys::split(key);
    need!(parts.len() == 4 && parts[2] == "clips", Usage, "Name a clip to move, such as \"Velvet keys/Hook\"");
    let mut clip = get(song, key)?.clone();
    if let Some(start) = start {
        clip["start"] = start.into()
    }
    remove(song, key)?;
    let track = track.map_or_else(|| format!("/tracks/{}", parts[1]), String::from);
    push(song, &track, "clips", clip)?;
    Ok(format!("{track}/clips/{}", parts[3]))
}

/// Seconds of audio in a WAV file, if it is one.
pub fn wav_seconds(data: &[u8]) -> Option<f64> {
    let word = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    if data.get(..4)? != b"RIFF" || data.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut rate) = (12, None);
    while let (Some(name), Some(size)) = (data.get(at..at + 4), word(at + 4)) {
        match name {
            b"fmt " => rate = word(at + 16).filter(|r| *r > 0),
            b"data" => return Some(f64::from(size.min((data.len() - at - 8) as u32)) / f64::from(rate?)),
            _ => {}
        }
        at = at.checked_add(8 + size as usize + (size as usize & 1))?;
    }
    None
}

/// Add a recording as a clip, on a new audio track unless one is named.
pub fn add_audio(
    store: &Store,
    song: &mut Value,
    file: &Path,
    track: Option<&str>,
    start: f64,
    length: Option<f64>,
) -> Result<String> {
    let data = std::fs::read(file).with_context(|| format!("Could not read {}", file.display()))?;
    need!(data.len() as u64 <= crate::store::LIMIT / 2, Invalid, "A recording can be up to 128 MiB");
    let known = [&b"RIFF"[..], b"fLaC", b"OggS", b"ID3", b"FORM", b"\xff\xfb", b"\xff\xf3", b"\xff\xfa"];
    need!(
        known.iter().any(|k| data.starts_with(k)) || data.get(4..8) == Some(b"ftyp"),
        Invalid,
        "{} is not an audio file",
        file.display()
    );
    let length = match (length, wav_seconds(&data)) {
        (Some(length), _) => length,
        (None, Some(seconds)) => (seconds * number(song, "bpm") / 60.).max(0.01),
        _ => fail!(Usage, "Give the clip's length in beats with --length. It can only be read from WAV files."),
    };
    let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let track = match track {
        Some(track) => track.to_owned(),
        None => add_track(song, &name, "audio", false)?,
    };
    let sample = store.put_audio(data);
    add_clip(song, &track, NewClip { name: &name, start, length, notes: vec![], sample: Some(sample) })
}

/// Tracks and clips with their keys, for choosing what to edit.
pub fn outline(ws: &Workspace, root: &str) -> Result<Value> {
    let song = crate::song::nested(&ws.store, root)?;
    let tracks: Vec<Value> = list(&song, "tracks")
        .iter()
        .map(|t| {
            let clips: Vec<Value> = list(t, "clips")
                .iter()
                .map(|c| {
                    let mut v = crate::diff::brief(c);
                    v["muted"] = c["muted"].clone();
                    v
                })
                .collect();
            let lanes: Vec<_> = list(t, "automation").iter().map(|l| keys::target_name(&l["target"])).collect();
            json!({
                "id": t["id"], "name": t["name"], "sound": t["sound"], "bus": t["bus"], "volume_db": t["volume_db"],
                "pan": t["pan"], "mute": t["mute"], "clips": clips, "automation": lanes,
            })
        })
        .collect();
    let cues: Vec<_> = list(&song, "cues").iter().map(crate::diff::brief).collect();
    Ok(json!({
        "name": song["name"], "key": song["key"], "bpm": song["bpm"], "meter": song["meter"],
        "tracks": tracks, "cues": cues, "recordings": list(&song, "samples").len(),
    }))
}
