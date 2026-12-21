//! A small song and a way to run the command line on it.
#![allow(dead_code)]
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

pub const KEYS: &str = "0000000000000001";
pub const BASS: &str = "0000000000000002";
pub const DRUMS: &str = "0000000000000003";
pub const INTRO: &str = "0000000000000011";
pub const HOOK: &str = "0000000000000012";
pub const LINE: &str = "0000000000000021";
pub const BEAT: &str = "0000000000000031";

pub fn note(pitch: u8, start: f64, duration: f64, velocity: f64) -> Value {
    json!({"pitch": pitch, "start": start, "duration": duration, "velocity": velocity})
}
pub fn clip(id: &str, name: &str, start: f64, notes: Vec<Value>) -> Value {
    json!({"id": id, "name": name, "start": start, "length": 4.0, "notes": notes})
}
pub fn track(id: &str, name: &str, sound: &str, clips: Vec<Value>) -> Value {
    json!({
        "id": id, "name": name, "sound": sound, "clips": clips, "volume_db": -6.0, "pan": 0.0, "mute": false,
        "solo": false, "cutoff": 20000.0, "drive": 0.0, "delay": 0.0, "space": 0.0,
    })
}
pub fn song() -> Value {
    json!({
        "name": "Test song", "key": "C major", "bpm": 100.0, "swing": 0.0, "repeat": false, "loop_start": 0.0,
        "loop_end": 16.0, "master_db": 0.0, "cues": [
            {"id": "00000000000000c1", "start": 0.0, "text": "Verse", "lyric": false},
        ],
        "tracks": [
            track(KEYS, "Keys", "keys", vec![
                clip(INTRO, "Intro", 0.0, vec![note(60, 0.0, 1.0, 0.8), note(64, 1.0, 1.0, 0.8), note(67, 2.0, 1.0, 0.8)]),
                clip(HOOK, "Hook", 4.0, vec![note(72, 0.0, 1.0, 0.8), note(71, 1.0, 1.0, 0.8)]),
            ]),
            track(BASS, "Bass", "bass", vec![clip(LINE, "Line", 0.0, vec![note(36, 0.0, 2.0, 0.9)])]),
            track(DRUMS, "Drums", "drums", vec![clip(BEAT, "Beat", 0.0, vec![note(36, 0.0, 0.5, 1.0)])]),
        ],
    })
}
pub fn vibe(project: &Value) -> Vec<u8> {
    json!({"format": "vibe-project", "version": 4, "project": project, "samples": []}).to_string().into_bytes()
}

pub struct Out {
    pub code: i32,
    pub value: Value,
    pub text: String,
}

pub struct Song {
    pub folder: TempDir,
    pub file: PathBuf,
}

impl Song {
    /// A song with one checkpoint on Main.
    pub fn new() -> Self {
        let song = Self::bare();
        song.ok(&["init", "-m", "Start"]);
        song
    }
    pub fn bare() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Song.vibe");
        fs::write(&file, vibe(&song())).unwrap();
        Self { folder, file }
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }
    pub fn store(&self) -> PathBuf {
        self.path("Song.vibe-versions")
    }

    pub fn command(&self, file: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mvc"));
        command.current_dir(self.folder.path()).arg("--json").arg("--song").arg(file).args(args).stdin(Stdio::null());
        for name in ["MVC_SONG", "MVC_AGENT", "MVC_MODEL", "MVC_THREAD", "MVC_AUTHOR", "MVC_TIME"] {
            command.env_remove(name);
        }
        command
    }
    pub fn run_in(&self, file: &Path, args: &[&str]) -> Out {
        let output = self.command(file, args).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        assert!(
            !value.is_null() || args[0] == "get",
            "{args:?} printed no JSON: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Out { code: output.status.code().unwrap(), value, text }
    }
    pub fn run(&self, args: &[&str]) -> Out {
        self.run_in(&self.file, args)
    }
    /// Run a command that must work.
    pub fn ok(&self, args: &[&str]) -> Value {
        self.ok_in(&self.file, args)
    }
    pub fn ok_in(&self, file: &Path, args: &[&str]) -> Value {
        let out = self.run_in(file, args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.text);
        out.value
    }
    /// Run a command that must fail in this way.
    pub fn fails(&self, args: &[&str], kind: &str) -> String {
        self.fails_in(&self.file, args, kind)
    }
    pub fn fails_in(&self, file: &Path, args: &[&str], kind: &str) -> String {
        let out = self.run_in(file, args);
        assert_ne!(out.code, 0, "{args:?} worked: {}", out.text);
        assert_eq!(out.value["error"]["kind"], kind, "{args:?}: {}", out.text);
        out.value["error"]["message"].as_str().unwrap().into()
    }
    pub fn commit(&self, summary: &str) -> String {
        self.ok(&["commit", "-m", summary])["id"].as_str().unwrap().into()
    }
    pub fn get(&self, key: &str) -> Value {
        self.ok_get(&self.file, key)
    }
    pub fn ok_get(&self, file: &Path, key: &str) -> Value {
        let out = self.run_in(file, &["get", key]);
        assert_eq!(out.code, 0, "{key}: {}", out.text);
        out.value
    }
    pub fn set(&self, key: &str, value: &str) {
        self.ok(&["set", key, value]);
    }
    /// Whether the history is valid and holds what every name needs.
    pub fn check(&self) {
        let store = self.store();
        let value = self.ok(&["check", store.to_str().unwrap()]);
        assert_eq!(value["valid"], true);
        assert_eq!(value["noncanonical_objects"], 0);
    }
    pub fn labels(value: &Value) -> Vec<String> {
        value["changes"].as_array().unwrap().iter().map(|c| c["label"].as_str().unwrap().to_owned()).collect()
    }
}
