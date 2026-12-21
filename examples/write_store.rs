//! Write a complete MVC store with nothing but JSON, SHA-256 and Zstandard.
//! The result is the demo store in `conformance/`.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Writes a new store. Changing a shared one also needs the lock in section 7.
struct Writer(PathBuf);

impl Writer {
    fn new(folder: &Path) -> io::Result<Self> {
        fs::create_dir_all(folder)?;
        fs::write(folder.join("FORMAT"), "vibe-versions 1")?;
        Ok(Self(folder.into()))
    }
    fn put(&self, folder: &str, data: &[u8], content: &[u8], suffix: &str) -> io::Result<String> {
        let digest: String = Sha256::digest(content).iter().map(|b| format!("{b:02x}")).collect();
        let path = self.0.join(folder).join(&digest[..2]).join(format!("{}{suffix}", &digest[2..]));
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, data)?;
        Ok(digest)
    }
    /// `serde_json` writes the canonical encoding of section 4.
    fn object(&self, value: &Value) -> io::Result<String> {
        let content = serde_json::to_vec(value)?;
        self.put("objects", &zstd::encode_all(&content[..], 0)?, &content, ".json.zst")
    }
    fn audio(&self, data: &[u8]) -> io::Result<String> {
        self.put("audio", data, data, ".bin")
    }
    fn checkpoint(&self, root: &str, summary: &str, minute: u8, parents: &[&str], author: Value) -> io::Result<String> {
        self.object(&json!({
            "parents": parents, "root": root, "author": author, "summary": summary,
            "time": format!("2026-12-21T20:{minute:02}:00Z"),
        }))
    }
    /// Objects first, names last, so a name never points to something missing.
    fn names(&self, refs: &Value) -> io::Result<()> {
        fs::write(self.0.join("versions.json"), serde_json::to_string_pretty(refs)? + "\n")
    }
}

/// A tenth of a second of A3 as a 16-bit mono WAV file.
fn tone() -> Vec<u8> {
    const RATE: u32 = 8000;
    const FRAMES: u32 = 800;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + FRAMES * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend([1u16, 1].map(u16::to_le_bytes).concat());
    wav.extend([RATE, RATE * 2].map(u32::to_le_bytes).concat());
    wav.extend([2u16, 16].map(u16::to_le_bytes).concat());
    wav.extend(b"data");
    wav.extend((FRAMES * 2).to_le_bytes());
    for i in 0..FRAMES {
        let wave = (std::f64::consts::TAU * 220. * f64::from(i) / f64::from(RATE)).sin();
        wav.extend(((9000. * wave).round() as i16).to_le_bytes())
    }
    wav
}

/// Copy the members of `more` into an object.
fn with(mut value: Value, more: Value) -> Value {
    for (name, v) in more.as_object().unwrap() {
        value[name] = v.clone()
    }
    value
}

/// Notes are rows of pitch, start, duration and velocity.
fn clip(id: &str, name: &str, start: f64, length: f64, notes: &[(u8, f64, f64, f64)], more: Value) -> Value {
    // Rows are sorted by start and pitch. `order` restores the player's order.
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&a, &b| (notes[a].1, notes[a].0).partial_cmp(&(notes[b].1, notes[b].0)).unwrap());
    let rows: Vec<_> = order.iter().map(|&i| notes[i]).collect();
    let mut value = json!({
        "kind": "clip", "id": id, "name": name, "start": start, "length": length, "notes": rows,
        "muted": false, "sample": null, "offset": 0.0, "reverse": false, "repeat": false,
        "gain_db": 0.0, "semitones": 0.0, "fade_in": 0.0, "fade_out": 0.0,
    });
    if !order.is_sorted() {
        value["order"] = json!(order)
    }
    with(value, more)
}

fn track(id: &str, name: &str, sound: &str, clips: &[&str], more: Value) -> Value {
    let value = json!({
        "kind": "track", "id": id, "name": name, "sound": sound, "clips": clips,
        "volume_db": -6.0, "pan": 0.0, "mute": false, "solo": false, "bus": false,
        "cutoff": 20000.0, "drive": 0.0, "delay": 0.0, "space": 0.2,
        "routing": {
            "output": null, "duck": null, "amount": 0.7, "release": 0.18, "sends": [[null, 0.25], [null, 0.25]],
        },
    });
    with(value, more)
}

pub fn write_demo(folder: &Path) -> io::Result<()> {
    let out = Writer::new(folder)?;
    let recording = out.audio(&tone())?;
    let lyric = out.object(&json!({
        "kind": "cue", "id": "00000000000000c1", "start": 0.0, "text": "Snow on the wire", "lyric": true,
    }))?;
    let fade = out.object(&json!({
        "kind": "lane", "id": "00000000000000a1", "target": "volume", "bypass": false,
        "points": [{"beat": 0.0, "value": -12.0}, {"beat": 6.0, "value": -6.0, "curve": "smooth"}],
    }))?;
    let song = |tracks: &[&str], bpm: f64, more: Value| {
        let value = json!({
            "kind": "project", "name": "Tinsel Waltz", "key": "F major", "bpm": bpm, "swing": 0.0,
            "repeat": false, "loop_start": 0.0, "loop_end": 12.0, "master_db": 0.0,
            "meter": [{"bar": 1, "start": 0.0, "numerator": 3, "denominator": 4}],
            "tracks": tracks, "cues": [lyric], "samples": [recording],
        });
        out.object(&with(value, more))
    };
    let musician = json!({"kind": "musician"});

    let chord = [(72, 0., 3., 0.7), (65, 0., 3., 0.8), (69, 0., 3., 0.75)];
    let chords = out.object(&clip("0000000000000011", "Chords", 0., 6., &chord, json!({})))?;
    let lanes = json!({"automation": [fade]});
    let keys = out.object(&track("0000000000000001", "Velvet keys", "keys", &[&chords], lanes.clone()))?;
    let hit = out.object(&clip("0000000000000021", "Bell", 0., 1., &[], json!({"sample": recording})))?;
    let tape = out.object(&track("0000000000000002", "Tape", "audio", &[&hit], json!({})))?;
    let start = out.checkpoint(&song(&[&keys, &tape], 96., json!({}))?, "Starting point", 0, &[], musician.clone())?;

    // One version adds a melody while the other changes the tempo.
    let melody = [(77, 3., 1.5, 0.9), (76, 4.5, 0.5, 0.7), (74, 5., 1., 0.8)];
    let hook = out.object(&clip("0000000000000012", "Hook", 6., 6., &melody, json!({})))?;
    let bright = out.object(&track("0000000000000001", "Velvet keys", "keys", &[&chords, &hook], lanes))?;
    let producer = json!({"kind": "producer", "thread": "", "model": "", "title": "Chorus"});
    let forked = out.checkpoint(&song(&[&bright, &tape], 96., json!({}))?, "Added a melody", 5, &[&start], producer)?;
    let faster = song(&[&keys, &tape], 104., json!({}))?;
    let faster = out.checkpoint(&faster, "Raised the tempo to 104", 7, &[&start], musician.clone())?;
    let both = song(&[&bright, &tape], 104., json!({}))?;
    let combined = out.checkpoint(&both, "Combined Brighter hook", 9, &[&faster, &forked], musician.clone())?;

    // A vendor member, an unused idea that was deleted, and a reserved name.
    let marked = song(&[&bright], 104., json!({"x-example-mood": "wintry"}))?;
    let marked = out.checkpoint(&marked, "Removed Tape", 12, &[&combined], musician.clone())?;
    let slow = song(&[&keys, &tape], 60., json!({}))?;
    let slow = out.checkpoint(&slow, "Tried half speed", 14, &[&start], musician)?;
    out.names(&json!({
        "HEAD": "Main",
        "Brighter hook": forked,
        "Main": marked,
        "deleted/1797883200/5d3f0a917c2be468/Half speed": slow,
        "future/Pinned": start,
        "tag/First mix": start,
    }))
}

#[allow(dead_code)]
fn main() -> io::Result<()> {
    match std::env::args_os().nth(1) {
        Some(folder) => write_demo(Path::new(&folder)),
        None => {
            eprintln!("usage: cargo run --example write_store NEW_FOLDER");
            std::process::exit(2)
        }
    }
}
