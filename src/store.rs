//! The store of sections 3 to 7: objects, recordings, names and the lock.
use crate::{
    disk,
    error::{fail, need},
    json::{self, digest, is_hash, list, strings, text},
    schema::{self, Schema},
};
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, TryLockError},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

pub const FORMAT: &str = "vibe-versions 1";
/// The largest object or recording that is read.
pub const LIMIT: u64 = 256 * 1024 * 1024;
const NAMES_LIMIT: usize = 1024 * 1024;
const WRITERS: usize = 24;
const DAY: u64 = 86_400;
/// How long deleted names, undo points and unused files are kept.
pub const KEEP: u64 = 30 * DAY;

/// Everything in `versions.json`: names and the checkpoints they point to.
/// `HEAD` holds the name of a version instead.
pub type Refs = BTreeMap<String, String>;

enum Staged {
    Object(Arc<Value>),
    Audio(Arc<[u8]>),
}

/// One song's history. New content stays in memory until a name needs it.
pub struct Store {
    dir: PathBuf,
    objects: Mutex<HashMap<String, Arc<Value>>>,
    staged: Mutex<HashMap<String, Staged>>,
    /// Old files that new content reuses. Collection could remove them first.
    reused: Mutex<BTreeSet<PathBuf>>,
    graph: OnceLock<HashMap<String, Arc<Value>>>,
    /// Checkpoints that names reached when a copy started.
    kept: OnceLock<HashSet<String>>,
}

/// What a change to the names was, for the journal.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub command: String,
    /// The working copy that made the change. Empty for the main one.
    pub copy: String,
    /// Song before and after, if the change rewrote the working file.
    pub file: Option<(String, String)>,
    /// Version before and after, if a linked working copy switched.
    pub version: Option<(String, String)>,
    /// Checkpoint the file was based on before and after an update.
    pub base: Option<(String, String)>,
    /// Set by undo and redo: the entry they reversed.
    pub reverses: Option<String>,
}

impl Entry {
    pub fn new(command: &str) -> Self {
        Self { command: command.into(), ..Self::default() }
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The path of an object relative to the store.
pub fn object_path(hash: &str) -> PathBuf {
    format!("objects/{}/{}.json.zst", &hash[..2], &hash[2..]).into()
}
pub fn audio_path(hash: &str) -> PathBuf {
    format!("audio/{}/{}.bin", &hash[..2], &hash[2..]).into()
}

/// The version a name refers to, if the name is one.
pub fn is_version(name: &str) -> bool {
    name != "HEAD" && !name.contains('/')
}
/// Versions and their checkpoints.
pub fn versions(refs: &Refs) -> impl Iterator<Item = (&str, &str)> {
    refs.iter().filter(|(k, _)| is_version(k)).map(|(k, v)| (k.as_str(), v.as_str()))
}
/// Names below a prefix such as `tag/`, without the prefix.
pub fn names<'a>(refs: &'a Refs, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    refs.range(prefix.to_owned()..).map_while(move |(k, v)| Some((k.strip_prefix(prefix)?, v.as_str())))
}
/// Every checkpoint that a name points to.
pub fn tips(refs: &Refs) -> impl Iterator<Item = &str> {
    refs.iter().filter(|(k, _)| *k != "HEAD").map(|(_, v)| v.as_str())
}
/// Keep a checkpoint that a change is about to drop, so undo can bring it back.
pub fn protect(refs: &mut Refs, name: &str, hash: &str) {
    let last = name.rsplit('/').next().unwrap_or(name);
    if !names(refs, "undo/").any(|(_, v)| v == hash) {
        refs.insert(format!("undo/{}/{}/{last}", now(), json::new_id()), hash.into());
    }
}

/// The objects an object refers to, then the recordings.
fn links(value: &Value) -> (Vec<&str>, Vec<&str>) {
    let mut objects: Vec<_> =
        ["parents", "tracks", "cues", "clips", "automation"].iter().flat_map(|name| strings(value, name)).collect();
    objects.extend(value.get("root").and_then(Value::as_str));
    (objects, strings(value, "samples").collect())
}

pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::bulk::compress(data, 3)?)
}

impl Store {
    /// Open a store folder. It may be empty, but it must exist.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = std::path::absolute(dir)?;
        need!(dir.is_dir(), NotFound, "{} is not a history folder", dir.display());
        let store = Self::at(dir);
        store.format()?;
        Ok(store)
    }
    /// Open a store folder, creating it if needed.
    pub fn create(dir: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let store = Self::open(dir)?;
        let _lock = store.lock()?;
        if store.format()?.is_none() {
            disk::write(&store.dir.join("FORMAT"), FORMAT.as_bytes())?;
        }
        Ok(store)
    }
    /// A store that only ever lives in memory.
    pub(crate) fn scratch(dir: &Path) -> Self {
        Self::at(dir.to_path_buf())
    }
    fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            objects: Default::default(),
            staged: Default::default(),
            reused: Default::default(),
            graph: OnceLock::new(),
            kept: OnceLock::new(),
        }
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn format(&self) -> Result<Option<()>> {
        let Some(found) = disk::read_optional(&self.dir.join("FORMAT"))? else {
            need!(!self.dir.join("versions.json").exists(), Invalid, "Missing FORMAT");
            return Ok(None);
        };
        let found = String::from_utf8_lossy(&found[..found.len().min(128)]).into_owned();
        need!(found.trim() == FORMAT, Invalid, "Unsupported format {:?}", found.trim());
        Ok(Some(()))
    }

    // Names

    /// Read and check `versions.json`.
    pub fn refs(&self) -> Result<Refs> {
        let Some(data) = disk::read_optional(&self.dir.join("versions.json"))? else {
            return Ok(Refs::from([("HEAD".into(), "Main".into())]));
        };
        self.format()?;
        need!(data.len() <= NAMES_LIMIT, Invalid, "versions.json is larger than 1 MiB");
        let value = json::parse(&data)?;
        schema::validate(Schema::Versions, &value, "versions.json")?;
        let refs: Refs = serde_json::from_value(value)?;
        need!(refs.contains_key(&refs["HEAD"]), Invalid, "HEAD names a missing version");
        if let Some(name) = refs.keys().find(|k| is_version(k) && k.len() > 128) {
            fail!(Invalid, "Name too long: {name:?}")
        }
        Ok(refs)
    }

    fn lock(&self) -> Result<File> {
        let path = self.dir.join(".lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("Could not open {}", path.display()))?;
        let limit = std::env::var("MVC_LOCK_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        let start = Instant::now();
        let mut wait = 1;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(e.into()),
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed().as_secs() >= limit {
                        fail!(Busy, "Another program has been changing this history for {limit} seconds")
                    }
                    sleep(Duration::from_millis(wait));
                    wait = (wait * 2).min(16);
                }
            }
        }
    }

    /// Change names. The closure sees the current names under the lock, and an
    /// error from it publishes nothing. Content staged with [`Store::put`] that
    /// a name now reaches is written first.
    pub fn transact<T>(&self, command: &str, change: impl FnOnce(&mut Refs) -> Result<T>) -> Result<T> {
        self.publish(&Entry::new(command), change)
    }

    pub(crate) fn publish<T>(&self, entry: &Entry, change: impl FnOnce(&mut Refs) -> Result<T>) -> Result<T> {
        let _lock = self.lock()?;
        let before = self.refs()?;
        let mut after = before.clone();
        let result = change(&mut after)?;
        if after == before {
            if entry.file.is_some() || entry.version.is_some() || entry.reverses.is_some() {
                self.record(entry, &before, &after)
            }
            return Ok(result);
        }
        let changed: Vec<_> =
            after.iter().filter(|(k, v)| before.get(*k) != Some(v)).map(|(k, v)| (k.as_str(), v.as_str())).collect();
        for (name, value) in &changed {
            if *name == "HEAD" {
                continue;
            }
            if is_version(name) {
                schema::name(name)?
            } else if let Some(tag) = name.strip_prefix("tag/") {
                schema::name(tag)?
            }
            need!(is_hash(value), Invalid, "{name:?} does not point to a checkpoint");
        }
        let head = after.get("HEAD").cloned().unwrap_or_default();
        need!(is_version(&head) && after.contains_key(&head), Invalid, "HEAD must name a version");
        self.write(changed.iter().filter(|(k, _)| *k != "HEAD").map(|(_, v)| *v))?;
        for (name, value) in &changed {
            if *name != "HEAD" {
                need!(self.checkpoint(value).is_ok(), Invalid, "{name:?} would point to a missing checkpoint")
            }
        }
        // Undo points expire. Everything they kept becomes collectable.
        let expired = now().saturating_sub(KEEP);
        after.retain(|k, _| {
            k.strip_prefix("undo/")
                .and_then(|k| k.split('/').next()?.parse::<u64>().ok())
                .is_none_or(|time| time >= expired)
        });
        let mut data = serde_json::to_vec_pretty(&after)?;
        data.push(b'\n');
        need!(data.len() <= NAMES_LIMIT, Refused, "This history has too many names. Run mvc gc.");
        disk::write(&self.dir.join("versions.json"), &data)?;
        self.record(entry, &before, &after);
        Ok(result)
    }

    // Journal

    fn record(&self, entry: &Entry, before: &Refs, after: &Refs) {
        let mut names = serde_json::Map::new();
        for name in before.keys().chain(after.keys()).filter(|k| !k.starts_with("undo/")) {
            if before.get(name) != after.get(name) {
                names.insert(name.clone(), json!([before.get(name), after.get(name)]));
            }
        }
        if names.is_empty() && entry.file.is_none() && entry.version.is_none() && entry.reverses.is_none() {
            return;
        }
        let mut row = json!({
            "id": json::new_id(), "time": timestamp(), "command": entry.command, "names": names,
        });
        if !entry.copy.is_empty() {
            row["copy"] = entry.copy.clone().into()
        }
        if let Some((before, after)) = &entry.file {
            row["file"] = json!([before, after])
        }
        if let Some((before, after)) = &entry.base {
            row["base"] = json!([before, after])
        }
        if let Some((before, after)) = &entry.version {
            row["version"] = json!([before, after])
        }
        if let Some(id) = &entry.reverses {
            row["reverses"] = id.clone().into()
        }
        // The names are already published, so a full disk must not fail this.
        let _ = self.append("journal", &format!("{row}\n"));
    }
    fn append(&self, name: &str, text: &str) -> Result<()> {
        let folder = self.dir.join("mvc");
        fs::create_dir_all(&folder)?;
        Ok(File::options().append(true).create(true).open(folder.join(name))?.write_all(text.as_bytes())?)
    }
    /// Every change made with this library, oldest first.
    pub fn journal(&self) -> Result<Vec<Value>> {
        let data = disk::read_optional(&self.dir.join("mvc/journal"))?.unwrap_or_default();
        Ok(data.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect())
    }

    // Content

    fn file(&self, path: &Path, hash: &str) -> Result<File> {
        need!(is_hash(hash), Invalid, "Invalid hash {hash:?}");
        match File::open(self.dir.join(path)) {
            Ok(file) => Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fail!(NotFound, "Missing content {hash}")
            }
            Err(e) => Err(e).with_context(|| format!("Could not read {hash}")),
        }
    }
    /// The exact stored text of an object, after checking its hash.
    pub fn object_bytes(&self, hash: &str) -> Result<Vec<u8>> {
        need!(is_hash(hash), Invalid, "Invalid hash {hash:?}");
        let mut packed = Vec::new();
        self.file(&object_path(hash), hash)?.read_to_end(&mut packed)?;
        let data = unpack(&packed).with_context(|| format!("Damaged object {hash}"))?;
        need!(digest(&data) == hash, Invalid, "Damaged object {hash}");
        Ok(data)
    }
    /// An object, verified and checked against the schema.
    pub fn get(&self, hash: &str) -> Result<Arc<Value>> {
        if let Some(v) = self.objects.lock().unwrap().get(hash) {
            return Ok(v.clone());
        }
        let value = Arc::new(json::parse(&self.object_bytes(hash)?)?);
        schema::validate(Schema::Object, &value, hash)?;
        self.objects.lock().unwrap().insert(hash.into(), value.clone());
        Ok(value)
    }
    /// An object of one kind.
    pub fn part(&self, hash: &str, kind: &str) -> Result<Arc<Value>> {
        let value = self.get(hash)?;
        need!(text(&value, "kind") == kind, Invalid, "{hash} is not a {kind}");
        Ok(value)
    }
    pub fn checkpoint(&self, hash: &str) -> Result<Arc<Value>> {
        let value = match self.graph.get().and_then(|g| g.get(hash)) {
            Some(v) => v.clone(),
            None => self.get(hash)?,
        };
        need!(value.get("kind").is_none(), Invalid, "{hash} is not a checkpoint");
        Ok(value)
    }
    /// The hash of a checkpoint's song.
    pub fn root(&self, checkpoint: &str) -> Result<String> {
        Ok(text(&*self.checkpoint(checkpoint)?, "root").into())
    }
    /// Read objects in parallel, so later calls to `get` are immediate.
    pub fn warm<'a>(&self, hashes: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let missing: Vec<&str> = {
            let objects = self.objects.lock().unwrap();
            let all: HashSet<_> = hashes.into_iter().collect();
            all.into_iter().filter(|h| !objects.contains_key(*h)).collect()
        };
        if missing.len() < 4 {
            return missing.into_iter().try_for_each(|h| self.get(h).map(drop));
        }
        missing.into_par_iter().try_for_each(|h| self.get(h).map(drop))
    }
    /// Add an object in memory and return its hash.
    pub fn put(&self, value: Value) -> String {
        let hash = digest(&json::canonical(&value));
        let value = Arc::new(value);
        self.staged.lock().unwrap().insert(hash.clone(), Staged::Object(value.clone()));
        self.objects.lock().unwrap().insert(hash.clone(), value);
        hash
    }
    /// Add a recording in memory and return its hash.
    pub fn put_audio(&self, data: Vec<u8>) -> String {
        let hash = digest(&data);
        self.staged.lock().unwrap().insert(hash.clone(), Staged::Audio(data.into()));
        hash
    }
    /// The original bytes of a recording.
    pub fn audio(&self, hash: &str) -> Result<Arc<[u8]>> {
        if let Some(Staged::Audio(data)) = self.staged.lock().unwrap().get(hash) {
            return Ok(data.clone());
        }
        need!(is_hash(hash), Invalid, "Invalid hash {hash:?}");
        let file = self.file(&audio_path(hash), hash)?;
        let size = file.metadata()?.len();
        need!(size <= LIMIT, Invalid, "Oversized recording {hash}");
        let mut data = Vec::with_capacity(size as usize);
        file.take(LIMIT).read_to_end(&mut data)?;
        need!(digest(&data) == hash, Invalid, "Damaged recording {hash}");
        Ok(data.into())
    }
    /// Whether a stored recording has exactly these bytes.
    pub fn audio_is(&self, hash: &str, data: &[u8]) -> bool {
        let same = || -> Result<bool> {
            let mut file = File::open(self.dir.join(audio_path(hash)))?;
            if file.metadata()?.len() != data.len() as u64 {
                return Ok(false);
            }
            let mut part = vec![0; 256 * 1024];
            for expected in data.chunks(part.len()) {
                file.read_exact(&mut part[..expected.len()])?;
                if part[..expected.len()] != *expected {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        is_hash(hash) && same().unwrap_or(false)
    }
    pub fn has_audio(&self, hash: &str) -> bool {
        is_hash(hash) && (self.staged.lock().unwrap().contains_key(hash) || self.dir.join(audio_path(hash)).exists())
    }

    /// Write the staged content that these hashes reach. A file that exists is
    /// never replaced.
    pub fn write<'a>(&self, tips: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let mut batch = vec![];
        let mut staged = self.staged.lock().unwrap();
        let mut queue: Vec<String> = tips.into_iter().map(Into::into).collect();
        while let Some(hash) = queue.pop() {
            if let Some(item) = staged.remove(&hash) {
                if let Staged::Object(value) = &item {
                    let (objects, audio) = links(value);
                    queue.extend(objects.into_iter().chain(audio).map(Into::into));
                }
                batch.push((hash, item));
            }
        }
        drop(staged);
        let old = SystemTime::now() - Duration::from_secs(DAY);
        let put = || {
            batch
                .par_iter()
                .map(|(hash, item)| {
                    let path = match item {
                        Staged::Object(_) => object_path(hash),
                        Staged::Audio(_) => audio_path(hash),
                    };
                    let full = self.dir.join(&path);
                    match fs::metadata(&full) {
                        Ok(found) => {
                            if found.modified().is_ok_and(|t| t > old) {
                                return Ok(None);
                            }
                            // Collection keeps recent files, so make this one recent.
                            if let Ok(file) = File::options().write(true).open(&full) {
                                let _ = file.set_modified(SystemTime::now());
                            }
                            return Ok(Some(path));
                        }
                        Err(_) => {
                            _ = match item {
                                Staged::Object(value) => disk::write(&full, &compress(&json::canonical(value))?)?,
                                Staged::Audio(data) => disk::write(&full, data)?,
                            }
                        }
                    }
                    Ok(None)
                })
                .collect::<Result<Vec<_>>>()
        };
        // Writers mostly wait for the disk, so use more than there are processors.
        let pool = (batch.len() > WRITERS).then(|| rayon::ThreadPoolBuilder::new().num_threads(WRITERS).build());
        let reused = match pool {
            Some(Ok(pool)) => pool.install(put),
            _ => put(),
        };
        match reused {
            Ok(paths) => self.reused.lock().unwrap().extend(paths.into_iter().flatten()),
            Err(e) => {
                // Keep the content, so another attempt can write it.
                self.staged.lock().unwrap().extend(batch);
                return Err(e);
            }
        }
        for path in &*self.reused.lock().unwrap() {
            need!(self.dir.join(path).exists(), Stale, "Unused content was just removed. Try again.")
        }
        Ok(())
    }

    // History

    /// Load the cache of checkpoints. Every line is checked against its hash.
    fn graph(&self) -> &HashMap<String, Arc<Value>> {
        self.graph.get_or_init(|| {
            let data = disk::read_optional(&self.dir.join("mvc/graph")).ok().flatten().unwrap_or_default();
            let lines: Vec<_> = data.split(|b| *b == b'\n').collect();
            lines
                .par_iter()
                .filter_map(|line| {
                    let (hash, body) = line.split_at_checked(64)?;
                    let hash = std::str::from_utf8(hash).ok()?;
                    if !is_hash(hash) || digest(body) != hash {
                        return None;
                    }
                    let value: Value = json::parse(body).ok()?;
                    schema::validate(Schema::Object, &value, hash).ok()?;
                    value.get("kind").is_none().then(|| (hash.to_owned(), Arc::new(value)))
                })
                .collect()
        })
    }
    /// Every checkpoint reachable from these hashes. Long walks fill a cache.
    pub fn walk<'a>(&self, tips: impl IntoIterator<Item = &'a str>) -> Result<HashMap<String, Arc<Value>>> {
        let mut found: HashMap<String, Arc<Value>> = HashMap::new();
        let mut read = 0;
        let mut wave: Vec<String> = tips.into_iter().map(Into::into).collect();
        while !wave.is_empty() {
            wave.sort_unstable();
            wave.dedup();
            wave.retain(|h| !found.contains_key(h));
            if read > 32 {
                self.graph();
            }
            let nodes: Vec<_> = if wave.len() > 4 {
                wave.par_iter().map(|h| self.checkpoint(h)).collect::<Result<_>>()?
            } else {
                wave.iter().map(|h| self.checkpoint(h)).collect::<Result<_>>()?
            };
            read += nodes.len();
            let mut next = vec![];
            for (hash, node) in wave.drain(..).zip(nodes) {
                next.extend(strings(&node, "parents").map(String::from));
                found.insert(hash, node);
            }
            wave = next;
        }
        if read > 32 {
            let known = self.graph();
            let staged = self.staged.lock().unwrap();
            let mut text = String::new();
            for (hash, node) in &found {
                if !known.contains_key(hash) && !staged.contains_key(hash) {
                    let body = json::canonical(node);
                    if digest(&body) == *hash {
                        text.push_str(hash);
                        text.push_str(std::str::from_utf8(&body)?);
                        text.push('\n');
                    }
                }
            }
            drop(staged);
            // Checkpoints from another writer may not be canonical and stay out.
            if text.len() > 8 * 1024 {
                let _ = self.append("graph", &text);
            }
        }
        Ok(found)
    }

    /// Paths of every object and recording these checkpoints need, relative to
    /// the store folder.
    pub fn reachable<I, S>(&self, tips: I) -> Result<BTreeSet<PathBuf>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let tips: Vec<S> = tips.into_iter().collect();
        let checkpoints = self.walk(tips.iter().map(AsRef::as_ref))?;
        let mut objects: HashSet<String> = HashSet::new();
        let mut audio: HashSet<String> = HashSet::new();
        let mut wave: Vec<String> =
            checkpoints.values().map(|c| text(c, "root").to_owned()).collect::<HashSet<_>>().into_iter().collect();
        while !wave.is_empty() {
            let found = wave
                .par_iter()
                .map(|h| {
                    let value = self.get(h)?;
                    let (o, a) = links(&value);
                    Ok((
                        o.into_iter().map(String::from).collect::<Vec<_>>(),
                        a.into_iter().map(String::from).collect::<Vec<_>>(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            objects.extend(wave.drain(..));
            let mut next = HashSet::new();
            for (o, a) in found {
                next.extend(o.into_iter().filter(|h| !objects.contains(h)));
                audio.extend(a);
            }
            wave = next.into_iter().collect();
        }
        Ok(checkpoints
            .keys()
            .chain(&objects)
            .map(|h| object_path(h))
            .chain(audio.iter().map(|h| audio_path(h)))
            .collect())
    }

    /// Paths of one song's objects and recordings.
    pub fn song_paths(&self, root: &str) -> Result<BTreeSet<PathBuf>> {
        let mut paths = BTreeSet::new();
        let mut queue = vec![root.to_owned()];
        while let Some(hash) = queue.pop() {
            if paths.insert(object_path(&hash)) {
                let value = self.get(&hash)?;
                let (objects, audio) = links(&value);
                queue.extend(objects.into_iter().map(String::from));
                paths.extend(audio.into_iter().map(audio_path));
            }
        }
        Ok(paths)
    }
    /// Whether a name already keeps this checkpoint, with all it needs.
    pub fn complete(&self, hash: &str) -> Result<bool> {
        if !self.dir.join(object_path(hash)).exists() {
            return Ok(false);
        }
        // A file alone may be left over from an interrupted copy.
        let kept = match self.kept.get() {
            Some(kept) => kept,
            None => {
                let refs = self.refs()?;
                let all = self.walk(tips(&refs))?.into_keys().collect();
                self.kept.get_or_init(|| all)
            }
        };
        Ok(kept.contains(hash))
    }

    /// Record a checkpoint in memory and return its hash.
    pub fn record_checkpoint(&self, parents: &[&str], root: &str, author: &Value, summary: &str) -> String {
        self.put(json!({
            "parents": parents, "root": root, "author": author,
            "summary": summary, "time": timestamp(),
        }))
    }

    /// Remove what no name reaches once it is older than `age` seconds.
    /// Returns the number of files and their size.
    pub fn collect(&self, age: u64, dry_run: bool) -> Result<(usize, u64)> {
        let _lock = self.lock()?;
        let refs = self.refs()?;
        let used = self.reachable(tips(&refs))?;
        let old = SystemTime::now() - Duration::from_secs(age);
        let mut removed = (0, 0);
        for kind in ["objects", "audio"] {
            let Ok(folders) = fs::read_dir(self.dir.join(kind)) else { continue };
            for folder in folders {
                let folder = folder?;
                if !folder.file_type()?.is_dir() {
                    continue;
                }
                for file in fs::read_dir(folder.path())? {
                    let file = file?;
                    let path = PathBuf::from(kind).join(folder.file_name()).join(file.file_name());
                    let name = file.file_name().to_string_lossy().into_owned();
                    let ours = name.ends_with(".tmp") || name.ends_with(".json.zst") || name.ends_with(".bin");
                    let info = file.metadata()?;
                    if ours && info.is_file() && !used.contains(&path) && info.modified()? <= old {
                        removed.0 += 1;
                        removed.1 += info.len();
                        if !dry_run {
                            fs::remove_file(file.path())?
                        }
                    }
                }
            }
        }
        Ok(removed)
    }
}

pub fn unpack(packed: &[u8]) -> Result<Vec<u8>> {
    // Most frames state their size, which allows one exact allocation.
    if let Ok(Some(size)) = zstd::zstd_safe::get_frame_content_size(packed)
        && size <= 16 * 1024 * 1024
        && let Ok(data) = zstd::bulk::decompress(packed, size as usize)
    {
        return Ok(data);
    }
    let mut data = Vec::new();
    zstd::Decoder::new(packed)?.take(LIMIT + 1).read_to_end(&mut data)?;
    need!(data.len() as u64 <= LIMIT, Invalid, "Oversized object");
    Ok(data)
}

/// Read one of mvc's own JSON files beside the history.
pub fn read_side(store: &Store, name: &str) -> Result<Option<Value>> {
    disk::read_optional(&store.dir.join("mvc").join(name))?.map(|data| json::parse(&data)).transpose()
}
pub fn write_side(store: &Store, name: &str, value: &Value) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    disk::write(&store.dir.join("mvc").join(name), &data).map(drop)
}

/// The time now, in the form section 5 asks for.
pub fn timestamp() -> String {
    // Fixed for tests and reproducible imports.
    if let Ok(fixed) = std::env::var("MVC_TIME")
        && schema::is_time(&fixed)
    {
        return fixed;
    }
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("a time always formats")
}

/// Count the notes in a clip.
pub fn note_count(clip: &Value) -> usize {
    list(clip, "notes").len()
}
