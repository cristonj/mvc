//! Compare everyday commands with Git, on the same song in the same folder.
//!
//! Both programs run as separate processes with their default settings, so
//! every number includes starting the program. Times are medians.
//!
//! ```sh
//! cargo build --release
//! cargo run --release --example bench [SONG.vibe]
//! ```
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const EDITS: usize = 30;
const REPEATS: usize = 9;

/// 24 tracks with 16 clips each, and 8 MB of recordings.
fn sample_song() -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut seed = 7u32;
    let mut random = move || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 16
    };
    let recording = |frames: u32, random: &mut dyn FnMut() -> u32| {
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + frames * 2).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data");
        wav.extend((frames * 2).to_le_bytes());
        // Noise, because real recordings barely compress either.
        wav.extend((0..frames).flat_map(|_| (random() as i16 / 4).to_le_bytes()));
        STANDARD.encode(wav)
    };
    let samples: Vec<String> = (0..4).map(|_| recording(1_000_000, &mut random)).collect();
    let tracks: Vec<Value> = (0..24)
        .map(|t| {
            let clips: Vec<Value> = (0..16)
                .map(|c| {
                    let notes: Vec<Value> = (0..32)
                        .map(|n| {
                            json!({
                                "pitch": 36 + random() % 48, "start": n as f64 / 2., "duration": 0.5,
                                "velocity": (random() % 100) as f64 / 100.,
                            })
                        })
                        .collect();
                    json!({
                        "id": format!("{:016x}", 0x10_000 + t * 100 + c), "name": format!("Clip {c}"),
                        "start": c * 16, "length": 16, "notes": notes,
                    })
                })
                .collect();
            json!({
                "id": format!("{:016x}", t + 1), "name": format!("Track {t}"), "sound": "keys", "clips": clips,
                "volume_db": -6, "pan": 0, "mute": false, "solo": false, "cutoff": 20000, "drive": 0, "delay": 0,
                "space": 0,
            })
        })
        .chain((0..4).map(|i| {
            json!({
                "id": format!("{:016x}", 0x100 + i), "name": format!("Take {i}"), "sound": "audio",
                "volume_db": -6, "pan": 0, "mute": false, "solo": false, "cutoff": 20000, "drive": 0, "delay": 0,
                "space": 0, "clips": [{
                    "id": format!("{:016x}", 0x200 + i), "name": "Take", "start": i * 64, "length": 32, "sample": i,
                }],
            })
        }))
        .collect();
    json!({
        "format": "vibe-project", "version": 4, "samples": samples,
        "project": {
            "name": "Benchmark", "key": "C major", "bpm": 100, "swing": 0, "repeat": false, "loop_start": 0,
            "loop_end": 16, "master_db": 0, "cues": [], "tracks": tracks,
        },
    })
}

struct Side {
    program: PathBuf,
    folder: PathBuf,
}
impl Side {
    fn run(&self, args: &[&str]) -> Duration {
        let (time, worked) = self.attempt(args);
        assert!(worked, "{} {args:?} failed", self.program.display());
        time
    }
    fn attempt(&self, args: &[&str]) -> (Duration, bool) {
        let mut command = Command::new(&self.program);
        command.current_dir(&self.folder).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // Only what this benchmark sets, not what this computer is set up with.
        command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", self.folder.join("none"));
        for name in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
            command.env(name, "bench");
        }
        for name in ["MVC_SONG", "MVC_AUTHOR", "MVC_AGENT"] {
            command.env_remove(name);
        }
        let start = Instant::now();
        let status = command.status().unwrap();
        (start.elapsed(), status.success())
    }
}

fn median(mut times: Vec<Duration>) -> f64 {
    times.sort();
    times[times.len() / 2].as_secs_f64() * 1000.
}
fn size(folder: &Path) -> f64 {
    let mut total = 0;
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let data = entry.metadata().unwrap();
        total += if data.is_dir() { (size(&entry.path()) * 1e6) as u64 } else { data.len() }
    }
    total as f64 / 1e6
}

/// The same song as `mvc` and Vibe save it, with an ID for every part.
fn tidy(data: &[u8]) -> Value {
    let folder = tempfile::tempdir().unwrap();
    let store = mvc::Store::create(folder.path()).unwrap();
    let root = mvc::song::import(&store, data, None).unwrap();
    serde_json::from_slice(&mvc::song::export(&store, &root).unwrap()).unwrap()
}

fn main() {
    let mvc = std::env::current_exe()
        .unwrap()
        .ancestors()
        .nth(2)
        .unwrap()
        .join("mvc")
        .with_extension(std::env::consts::EXE_EXTENSION);
    assert!(mvc.exists(), "Run cargo build --release first");
    let mut song = tidy(&match std::env::args_os().nth(1) {
        Some(path) => fs::read(path).unwrap(),
        None => serde_json::to_vec(&sample_song()).unwrap(),
    });
    let root = tempfile::tempdir().unwrap();
    let side = |program: PathBuf, name: &str| {
        let folder = root.path().join(name);
        fs::create_dir_all(&folder).unwrap();
        Side { program, folder }
    };
    let (mvc, git) = (side(mvc, "mvc"), side("git".into(), "git"));
    let save = |song: &Value| {
        let data = serde_json::to_vec(song).unwrap();
        for s in [&mvc, &git] {
            fs::write(s.folder.join("song.vibe"), &data).unwrap()
        }
        data.len()
    };
    let bytes = save(&song);
    println!("Song: {:.1} MB, {EDITS} edits\n", bytes as f64 / 1e6);
    println!("| Task | mvc | Git |\n| --- | ---: | ---: |");
    let row = |name: &str, a: f64, b: f64| println!("| {name} | {a:.0} ms | {b:.0} ms |");
    git.run(&["init", "-q", "-b", "Main"]);
    let first = mvc.run(&["init"]);
    let start = Instant::now();
    git.run(&["add", "song.vibe"]);
    git.run(&["commit", "-qm", "Start"]);
    row("First checkpoint", first.as_secs_f64() * 1000., start.elapsed().as_secs_f64() * 1000.);

    let (mut status, mut commit) = ((vec![], vec![]), (vec![], vec![]));
    for i in 0..EDITS {
        let tracks = song["project"]["tracks"].as_array_mut().unwrap();
        let count = tracks.len();
        tracks[i % count]["pan"] = json!((i % 19) as f64 / 20. + 0.01);
        save(&song);
        // Take turns going first, so neither gets the warmer cache.
        for turn in [i % 2, 1 - i % 2] {
            if turn == 0 {
                status.0.push(mvc.run(&["status"]));
                commit.0.push(mvc.run(&["commit", "-m", "Edit"]));
            } else {
                status.1.push(git.run(&["status"]));
                commit.1.push(git.run(&["commit", "-qam", "Edit"]));
            }
        }
    }
    row("Status after an edit", median(status.0), median(status.1));
    row("Commit an edit", median(commit.0), median(commit.1));
    let both = |a: &[&str], b: &[&str]| {
        let times: Vec<_> = (0..REPEATS).map(|_| (mvc.run(a), git.run(b))).collect();
        (median(times.iter().map(|t| t.0).collect()), median(times.iter().map(|t| t.1).collect()))
    };
    std::thread::sleep(Duration::from_secs(1));
    let (a, b) = both(&["status"], &["status"]);
    row("Status without changes", a, b);
    let (a, b) = both(&["log"], &["log"]);
    row("List the history", a, b);
    let (a, b) = both(&["log", "--changes"], &["log", "--stat"]);
    row("List what each checkpoint changed", a, b);
    let (a, b) = both(&["show", "HEAD~30"], &["show", "HEAD~30"]);
    row("Show an old change", a, b);

    let old = format!("HEAD~{}", EDITS / 2);
    mvc.run(&["branch", "Side", &old]);
    git.run(&["branch", "Side", &old]);
    let (mut a, mut b) = (vec![], vec![]);
    for i in 0..REPEATS {
        let version = ["Side", "Main"][i % 2];
        a.push(mvc.run(&["switch", version]));
        b.push(git.run(&["switch", "-q", version]));
    }
    row("Switch versions", median(a), median(b));
    mvc.run(&["switch", "Main"]);
    git.run(&["switch", "-q", "Main"]);

    // Another version changes a value that Main left alone since the split.
    let out = git.folder.join("song.vibe");
    git.run(&["switch", "-q", "Side"]);
    let mut other: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    other["project"]["bpm"] = json!(133);
    fs::write(&out, serde_json::to_vec(&other).unwrap()).unwrap();
    git.run(&["commit", "-qam", "Tempo"]);
    git.run(&["switch", "-q", "Main"]);
    mvc.run(&["switch", "Side"]);
    mvc.run(&["set", "bpm", "133"]);
    mvc.run(&["commit", "-m", "Tempo"]);
    mvc.run(&["switch", "Main"]);
    let a = mvc.run(&["merge", "Side"]).as_secs_f64() * 1000.;
    let (time, worked) = git.attempt(&["merge", "-q", "Side"]);
    let git_merge = if worked { format!("{:.0} ms", time.as_secs_f64() * 1000.) } else { "conflict".into() };
    println!("| Merge separate changes | {a:.0} ms | {git_merge} |");
    if !worked {
        git.run(&["merge", "--abort"]);
    }

    let loose = size(&git.folder.join(".git"));
    println!("| Size of the history | {:.1} MB | {loose:.1} MB |", size(&mvc.folder.join("song.vibe-versions")));
    let start = Instant::now();
    git.run(&["gc", "-q"]);
    println!(
        "\nAfter git gc, which took {:.1} s, Git's history is {:.1} MB.",
        start.elapsed().as_secs_f64(),
        size(&git.folder.join(".git"))
    );
}
