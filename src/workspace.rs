//! A working copy: one `.vibe` file, the version it has checked out, and the
//! store it shares with other working copies.
use crate::{
    diff,
    disk::{self, Stamp},
    error::{fail, need},
    history,
    json::text,
    schema, song,
    store::{self, Entry, Refs, Store},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// Set by `--song`, for this process.
static SONG: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn set_song(path: Option<PathBuf>) {
    *SONG.lock().unwrap() = path
}
/// The song from `--song` or `MVC_SONG`.
pub fn named_song() -> Option<PathBuf> {
    SONG.lock().unwrap().clone().or_else(|| std::env::var_os("MVC_SONG").map(Into::into))
}

/// What mvc knows about a working copy. Losing this file loses no music.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    /// Only for linked copies. The main copy follows HEAD.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// The checkpoint the file was last based on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    /// An unfinished merge, revert, pick, rebase or update.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bisect: Option<Value>,
}

/// The song a file held when it was last read, to avoid reading it again.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Seen {
    size: u64,
    time: u64,
    /// When it was read.
    at: u64,
    root: String,
    /// A stored song with the same music in another form.
    #[serde(default)]
    same: Option<String>,
}
impl Seen {
    /// Whether a file with this stamp is still the one that was read. A write
    /// within the resolution of the file system's clock could go unnoticed, so
    /// this is false for a file that was read right after it was written.
    fn matches(&self, stamp: Stamp) -> bool {
        let margin = if stamp.time.is_multiple_of(1_000_000) { 2_100_000_000 } else { 30_000_000 };
        self.size == stamp.size && self.time == stamp.time && self.at > self.time + margin
    }
}

pub struct Workspace {
    pub store: Store,
    /// The `.vibe` file. It may not exist if only the history was given.
    pub file: PathBuf,
    /// Empty for the main copy.
    pub name: String,
    state: RefCell<State>,
    /// The song read last, and the one it was compared with.
    loaded: RefCell<Option<(Seen, Option<String>)>>,
}

/// Held while a command changes a working copy.
pub struct Hold(#[allow(dead_code)] File);

fn nanos() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
}

pub fn store_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push("-versions");
    file.with_file_name(name)
}
fn link_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push("-link");
    file.with_file_name(name)
}

/// The songs with a history in one folder.
fn songs(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let song = name.strip_suffix(".vibe-versions").or_else(|| name.strip_suffix(".vibe-link"))?;
            Some(folder.join(format!("{song}.vibe")))
        })
        .collect();
    found.sort();
    found
}

impl Workspace {
    /// Open the working copy at a path, which may be a `.vibe` file, its
    /// history folder or a folder with one song. Without a path, use `--song`,
    /// then `MVC_SONG`, then the current folder and the folders above it.
    pub fn find<P: AsRef<Path>>(path: Option<P>) -> Result<Self> {
        let given = match path.map(|p| p.as_ref().to_path_buf()).or_else(named_song) {
            Some(path) => std::path::absolute(path)?,
            None => {
                let here = std::env::current_dir()?;
                let Some(folder) = here.ancestors().find(|f| !songs(f).is_empty()) else {
                    fail!(NotFound, "No song history here. Run mvc init SONG.vibe, or name a song with --song.")
                };
                folder.to_path_buf()
            }
        };
        let name = given.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Some(song) = name.strip_suffix("-versions") {
            return Self::open(given.with_file_name(song));
        }
        if given.is_dir() {
            let mut found = songs(&given);
            // The song itself comes before working copies made from it.
            if found.iter().filter(|p| !link_path(p).exists()).count() == 1 {
                found.retain(|p| !link_path(p).exists())
            }
            return match found.as_slice() {
                [] if given.join("FORMAT").is_file() => {
                    Self::open_at(Store::open(&given)?, given.join("song.vibe"), "")
                }
                [] => fail!(NotFound, "{} holds no song with a history", given.display()),
                [song] => Self::open(song.clone()),
                all => {
                    let names: Vec<_> =
                        all.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy()).collect();
                    fail!(Usage, "Several songs are here. Choose one with --song: {}", names.join(", "))
                }
            };
        }
        Self::open(given)
    }

    fn open(file: PathBuf) -> Result<Self> {
        let link = link_path(&file);
        if let Some(data) = disk::read_optional(&link)? {
            #[derive(Deserialize)]
            struct Link {
                store: PathBuf,
                name: String,
            }
            let Ok(found) = serde_json::from_slice::<Link>(&data) else {
                fail!(Invalid, "{} is not a working copy link", link.display())
            };
            schema::name(&found.name)?;
            let folder = file.parent().unwrap_or(Path::new(".")).join(found.store);
            return Self::open_at(Store::open(folder)?, file, &found.name);
        }
        let folder = store_path(&file);
        if !folder.is_dir() {
            need!(file.exists(), NotFound, "{} does not exist", file.display());
            fail!(NotFound, "{} has no history yet. Run mvc init first.", file.display())
        }
        Self::open_at(Store::open(folder)?, file, "")
    }

    pub(crate) fn open_at(store: Store, file: PathBuf, name: &str) -> Result<Self> {
        let ws = Self { store, file, name: name.into(), state: RefCell::default(), loaded: RefCell::default() };
        ws.reload()?;
        need!(
            name.is_empty() || ws.state.borrow().version.is_some(),
            NotFound,
            "The working copy {name:?} was removed from this history"
        );
        Ok(ws)
    }
    /// Something outside a history that changes it, such as a push.
    pub(crate) fn visitor(store: Store) -> Self {
        Self {
            store,
            file: PathBuf::new(),
            name: "(remote)".into(),
            state: RefCell::default(),
            loaded: RefCell::default(),
        }
    }
    /// Read the state again, after another process may have changed it.
    pub fn reload(&self) -> Result<()> {
        let data = disk::read_optional(&self.state_path("json"))?;
        *self.state.borrow_mut() = match data {
            Some(data) => serde_json::from_slice(&data).with_context(|| "Damaged working copy state")?,
            None => State::default(),
        };
        Ok(())
    }

    /// Start a history for a song file.
    pub fn init(file: &Path) -> Result<Self> {
        let file = std::path::absolute(file)?;
        need!(file.is_file(), NotFound, "{} does not exist", file.display());
        need!(!link_path(&file).exists(), Refused, "This song is a working copy of another history");
        // Read the song first, so a wrong file leaves nothing behind.
        let folder = store_path(&file);
        if !folder.exists() {
            let data = disk::read(&file)?;
            let scratch = Store::scratch(&folder);
            song::import(&scratch, &data, None)?;
        }
        Self::open_at(Store::create(folder)?, file, "")
    }

    // State

    fn state_path(&self, kind: &str) -> PathBuf {
        copy_path(&self.store, &self.name, kind)
    }
    pub fn state(&self) -> std::cell::Ref<'_, State> {
        self.state.borrow()
    }
    pub fn change(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        let mut state = self.state.borrow().clone();
        change(&mut state);
        disk::write(&self.state_path("json"), &serde_json::to_vec_pretty(&state)?)?;
        *self.state.borrow_mut() = state;
        Ok(())
    }
    /// Keep other commands away from this working copy.
    pub fn hold(&self) -> Result<Hold> {
        for attempt in 0..600 {
            if let Some(hold) = self.try_hold()? {
                self.reload()?;
                return Ok(hold);
            }
            std::thread::sleep(std::time::Duration::from_millis(if attempt < 20 { 5 } else { 50 }));
        }
        fail!(Busy, "Another command is still changing {}", self.file.display())
    }
    fn try_hold(&self) -> Result<Option<Hold>> {
        let path = self.state_path("lock");
        fs::create_dir_all(path.parent().unwrap())?;
        let file = File::options().create(true).truncate(false).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Hold(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    // Names

    /// The version that is checked out here.
    pub fn version(&self) -> Result<String> {
        self.version_in(&self.store.refs()?)
    }
    pub fn version_in(&self, refs: &Refs) -> Result<String> {
        Ok(match &self.state.borrow().version {
            Some(name) if !self.name.is_empty() => name.clone(),
            _ => refs["HEAD"].clone(),
        })
    }
    /// The latest checkpoint of the version checked out here.
    pub fn tip(&self) -> Result<Option<String>> {
        let refs = self.store.refs()?;
        Ok(refs.get(&self.version_in(&refs)?).cloned())
    }
    /// The checkpoint someone means. See [`history::find`].
    pub fn find_checkpoint(&self, typed: &str) -> Result<String> {
        let refs = self.store.refs()?;
        history::find(&self.store, &refs, &self.version_in(&refs)?, typed)
    }

    /// The checkpoint the file is based on. It is older than the tip when
    /// another working copy added checkpoints to this version.
    pub fn base(&self, refs: &Refs) -> Result<Option<String>> {
        let version = self.version_in(refs)?;
        let Some(tip) = refs.get(&version) else { return Ok(None) };
        let known = self.state.borrow().tip.clone();
        if known.as_deref() == Some(tip) {
            return Ok(Some(tip.clone()));
        }
        // Other programs save the file and the version together, and do not
        // write to the journal. So step back only over journaled changes from
        // elsewhere.
        let mut at = tip.clone();
        for row in self.store.journal()?.iter().rev() {
            let change = &row["names"][&version];
            if text(row, "copy") != self.name && change[1] == at.as_str() {
                match change[0].as_str() {
                    Some(old) => at = old.into(),
                    None => break,
                }
                if known.as_deref() == Some(&at) {
                    break;
                }
            }
        }
        Ok(Some(at))
    }

    // The song file

    fn seen(&self) -> Option<Seen> {
        serde_json::from_slice(&disk::read_optional(&self.state_path("seen")).ok()??).ok()
    }
    /// Remember what the file holds. Losing this only costs time.
    fn see(&self, stamp: Stamp, root: &str, same: Option<String>) -> Seen {
        let seen = Seen { size: stamp.size, time: stamp.time, at: nanos(), root: root.into(), same };
        let path = self.state_path("seen");
        let _ = fs::create_dir_all(path.parent().unwrap());
        let _ = fs::write(path, serde_json::to_vec(&seen).unwrap_or_default());
        seen
    }
    fn stamp(&self) -> Result<Option<Stamp>> {
        match fs::metadata(&self.file) {
            Ok(data) => Ok(Some(Stamp::of(&data))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("Could not read {}", self.file.display())),
        }
    }
    /// The song in the file, if that has not changed since it was read.
    fn fresh(&self, stamp: Stamp) -> Option<Seen> {
        self.seen().filter(|s| s.matches(stamp))
    }

    /// The hash of the song in the file, with the song in memory.
    /// `None` if there is no file.
    pub fn load(&self) -> Result<Option<String>> {
        let refs = self.store.refs()?;
        let base = self.base(&refs)?.map(|b| self.store.root(&b)).transpose()?;
        let Some(stamp) = self.stamp()? else { return Ok(None) };
        if let Some(seen) = self.fresh(stamp)
            && Some(&seen.root) == base.as_ref()
        {
            return Ok(Some(seen.root));
        }
        if let Some((seen, from)) = &*self.loaded.borrow()
            && seen.matches(stamp)
            && *from == base
        {
            return Ok(Some(seen.root.clone()));
        }
        for _ in 0..5 {
            let Some(before) = self.stamp()? else { return Ok(None) };
            let data = disk::read(&self.file).with_context(|| format!("Could not read {}", self.file.display()))?;
            let root = song::import(&self.store, &data, base.as_deref())
                .with_context(|| format!("{} could not be read", self.file.display()))?;
            if self.stamp()? == Some(before) {
                let same = self.seen().filter(|s| s.root == root).and_then(|s| s.same);
                let seen = self.see(before, &root, same);
                self.loaded.replace(Some((seen, base)));
                return Ok(Some(root));
            }
        }
        fail!(Busy, "{} keeps changing while it is read", self.file.display())
    }
    /// Whether the file holds the same music as a stored song.
    pub fn holds(&self, root: &str) -> Result<bool> {
        let Some(stamp) = self.stamp()? else { return Ok(true) };
        if let Some(seen) = self.fresh(stamp)
            && (seen.root == root || seen.same.as_deref() == Some(root))
        {
            return Ok(true);
        }
        let Some(mine) = self.load()? else { return Ok(true) };
        let same = diff::same(&self.store, root, &mine)?;
        if same && mine != root {
            self.see(stamp, &mine, Some(root.into()));
        }
        Ok(same)
    }
    /// Whether the file has nothing that its checkpoint does not have.
    pub fn is_clean(&self) -> Result<bool> {
        match self.base(&self.store.refs()?)? {
            Some(base) => self.holds(&self.store.root(&base)?),
            None => Ok(!self.file.exists()),
        }
    }
    /// The song to compare with: the file, or the checkpoint without a file.
    pub fn current_root(&self) -> Result<Option<String>> {
        if let Some(root) = self.load()? {
            return Ok(Some(root));
        }
        self.tip()?.map(|t| self.store.root(&t)).transpose()
    }

    /// Replace the file with a stored song.
    pub fn write_song(&self, root: &str) -> Result<()> {
        let data = song::export(&self.store, root)?;
        let stamp = disk::write(&self.file, &data)?;
        self.see(stamp, root, None);
        Ok(())
    }
    /// Keep the file's unrecorded changes as an undo point. Returns its song.
    pub fn keep(&self, refs: &mut Refs, root: &str, why: &str) -> Result<()> {
        let base = self.base(refs)?;
        let parents: Vec<&str> = base.iter().map(String::as_str).collect();
        let author = json!({"kind": "musician"});
        let hash = self.store.record_checkpoint(&parents, root, &author, &format!("Unrecorded changes before {why}"));
        store::protect(refs, &self.version_in(refs)?, &hash);
        Ok(())
    }
    /// Write the version's current song into the file. The file must be clean.
    pub fn checkout_tip(&self) -> Result<()> {
        let _hold = self.hold()?;
        need!(self.is_clean()?, Unsaved, "{} has unrecorded changes", self.file.display());
        let Some(tip) = self.tip()? else { return Ok(()) };
        self.write_song(&self.store.root(&tip)?)?;
        self.change(|s| s.tip = Some(tip))
    }

    // Other working copies

    /// Every working copy of this history, the main one first.
    pub fn copies(&self) -> Result<Vec<Workspace>> {
        let main = if self.name.is_empty() {
            self.file.clone()
        } else {
            let folder = self.store.dir();
            folder
                .with_file_name(folder.file_name().unwrap_or_default().to_string_lossy().trim_end_matches("-versions"))
        };
        let mut all = vec![Workspace::open_at(Store::open(self.store.dir())?, main, "")?];
        let mut names: Vec<String> = fs::read_dir(self.store.dir().join("mvc/work"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".json")?.to_owned()))
            .collect();
        names.sort();
        for name in names {
            let copy = Workspace {
                store: Store::open(self.store.dir())?,
                file: PathBuf::new(),
                name,
                state: RefCell::default(),
                loaded: RefCell::default(),
            };
            copy.reload()?;
            let Some(file) = copy.state().file.clone() else { continue };
            all.push(Workspace { file, ..copy });
        }
        Ok(all)
    }

    /// Give this history another working copy.
    pub fn add(&self, name: &str, file: &Path, version: &str) -> Result<Workspace> {
        need!(
            name.chars().all(|c| c.is_alphanumeric() || "-_. ".contains(c))
                && name.starts_with(char::is_alphanumeric)
                && !name.ends_with(['.', ' '])
                && name.len() <= 64,
            Usage,
            "A working copy name uses letters, digits, spaces, dots, - and _"
        );
        let file = std::path::absolute(file)?;
        need!(!file.exists(), Refused, "{} already exists", file.display());
        need!(!store_path(&file).exists(), Refused, "{} already has a history", file.display());
        let state_path = copy_path(&self.store, name, "json");
        need!(!state_path.exists(), Refused, "There is already a working copy named {name:?}");
        let store = Store::open(self.store.dir())?;
        let refs = store.refs()?;
        let Some(tip) = refs.get(version).cloned() else { fail!(NotFound, "No version {version:?}") };
        let folder = file.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(folder)?;
        let link = json!({"store": relative(folder, store.dir()), "name": name});
        let state = State {
            version: Some(version.into()),
            file: Some(file.clone()),
            tip: Some(tip.clone()),
            ..State::default()
        };
        disk::write(&state_path, &serde_json::to_vec_pretty(&state)?)?;
        let made = || -> Result<Workspace> {
            disk::write(&link_path(&file), link.to_string().as_bytes())?;
            let copy = Workspace::open_at(store, file.clone(), name)?;
            copy.write_song(&copy.store.root(&tip)?)?;
            Ok(copy)
        };
        made().inspect_err(|_| {
            let _ = fs::remove_file(&state_path);
            let _ = fs::remove_file(link_path(&file));
        })
    }
    /// Forget a linked copy. Its version stays. Deletes the file on request.
    pub fn remove(self, delete_file: bool) -> Result<()> {
        need!(!self.name.is_empty(), Refused, "The main song cannot be removed");
        let hold = self.hold()?;
        if delete_file && self.file.exists() {
            fs::remove_file(&self.file)?
        }
        for path in [link_path(&self.file), self.state_path("json"), self.state_path("seen")] {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        drop(hold);
        let _ = fs::remove_file(self.state_path("lock"));
        Ok(())
    }
    /// The other copy that has a version checked out, if any.
    pub fn user_of(&self, version: &str) -> Result<Option<Workspace>> {
        for copy in self.copies()? {
            if copy.name != self.name && copy.version()? == version && copy.present() {
                return Ok(Some(copy));
            }
        }
        Ok(None)
    }
    /// Whether anything uses this copy. A bare history has no song file.
    pub fn present(&self) -> bool {
        self.file.exists()
    }
    pub fn label(&self) -> String {
        if self.name.is_empty() { "the main song".into() } else { format!("working copy {:?}", self.name) }
    }

    /// Publish a new tip for a version, and refresh the file of whichever
    /// working copy has it checked out if that copy has no other changes.
    /// Returns the copies that need `mvc update`.
    pub fn publish<T>(&self, entry: &Entry, change: impl FnOnce(&mut Refs) -> Result<T>) -> Result<(T, Vec<String>)> {
        // Look at the other copies first, while their files match their tips.
        let copies = self.copies()?;
        let mut others = vec![];
        for copy in copies.into_iter().filter(|c| c.name != self.name && c.present()) {
            let refs = copy.store.refs()?;
            let version = copy.version_in(&refs)?;
            others.push((version.clone(), refs.get(&version).cloned(), copy));
        }
        let before = self.store.refs()?;
        let result = self.store.publish(entry, change)?;
        let after = self.store.refs()?;
        let mut behind = vec![];
        for (version, old, copy) in others {
            let new = after.get(&version);
            if new == old.as_ref() || before.get(&version) == new {
                continue;
            }
            let refresh = || -> Result<bool> {
                // Never wait for another copy while holding this one.
                let Some(_hold) = copy.try_hold()? else { return Ok(false) };
                copy.reload()?;
                let (Some(old), Some(new)) = (&old, new) else { return Ok(false) };
                let based = copy.base(&before)?;
                if copy.state().operation.is_some()
                    || based.as_deref() != Some(old)
                    || !copy.holds(&copy.store.root(old)?)?
                {
                    return Ok(false);
                }
                copy.write_song(&copy.store.root(new)?)?;
                copy.change(|s| s.tip = Some(new.clone()))?;
                Ok(true)
            };
            if !refresh().unwrap_or(false) {
                behind.push(copy.label())
            }
        }
        Ok((result, behind))
    }
}

fn copy_path(store: &Store, name: &str, kind: &str) -> PathBuf {
    let folder = store.dir().join("mvc");
    if name.is_empty() {
        folder.join(format!("main.{kind}"))
    } else {
        folder.join("work").join(format!("{name}.{kind}"))
    }
}

/// A relative path if the folders share a root, so a project folder can move.
fn relative(from: &Path, to: &Path) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let shared = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    if shared == 0 {
        return to.to_string_lossy().into_owned();
    }
    let up = std::iter::repeat_n("..".to_owned(), a.len() - shared);
    let down = b[shared..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned());
    up.chain(down).collect::<Vec<_>>().join("/")
}
