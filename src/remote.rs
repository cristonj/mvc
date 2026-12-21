//! Sharing between stores: other folders, bundles and clones.
//!
//! A remote is another history folder, such as one on a shared drive. Content
//! has the same name everywhere, so only missing files are copied.
use crate::{
    disk,
    error::{fail, need},
    history::{self, is_ancestor},
    json::{self, is_hash, text},
    ops::{self, Done},
    schema, song,
    store::{self, Entry, Refs, Store, protect, versions},
    workspace::{Workspace, store_path},
};
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub fn remotes(store: &Store) -> Result<BTreeMap<String, String>> {
    let config = ops::config(store)?;
    Ok(config["remotes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect())
}
fn save(store: &Store, remotes: &BTreeMap<String, String>) -> Result<()> {
    let mut config = ops::config(store)?;
    config["remotes"] = json!(remotes);
    store::write_side(store, "config.json", &config)
}
pub fn add(store: &Store, name: &str, path: &str) -> Result<()> {
    schema::name(name)?;
    let mut all = remotes(store)?;
    need!(!all.contains_key(name), Refused, "There is already a remote {name:?}");
    let folder = folder(Path::new(path))?;
    need!(folder != store.dir(), Usage, "A history cannot be its own remote");
    all.insert(name.into(), folder.to_string_lossy().into_owned());
    save(store, &all)
}
pub fn remove(store: &Store, name: &str) -> Result<()> {
    let mut all = remotes(store)?;
    need!(all.remove(name).is_some(), NotFound, "No remote {name:?}");
    save(store, &all)?;
    let prefix = format!("remote/{name}/");
    store.publish(&Entry::new("remote remove"), |refs| {
        refs.retain(|k, _| !k.starts_with(&prefix));
        Ok(())
    })
}
/// The history folder for a path to a song or to the folder itself.
fn folder(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    Ok(if path.is_dir() || path.to_string_lossy().ends_with("-versions") { path } else { store_path(&path) })
}
fn open(store: &Store, name: &str) -> Result<(String, Store)> {
    let all = remotes(store)?;
    match all.get(name) {
        Some(path) => {
            Ok((name.into(), Store::open(path).with_context(|| format!("Could not open the remote {name}"))?))
        }
        None => fail!(NotFound, "No remote {name:?}. Add one with mvc remote add {name} PATH."),
    }
}

/// Copy everything these checkpoints need that the other store lacks.
/// Each file is checked against its hash on the way.
pub fn copy(from: &Store, to: &Store, tips: &[&str]) -> Result<usize> {
    // Walk checkpoints only as far as the other store does not have them.
    let mut wave: Vec<String> = tips.iter().map(|t| t.to_string()).collect();
    let mut seen = HashSet::new();
    let mut nodes = vec![];
    while let Some(hash) = wave.pop() {
        need!(is_hash(&hash), Invalid, "Invalid hash {hash:?}");
        if !seen.insert(hash.clone()) || to.complete(&hash)? {
            continue;
        }
        let node = from.checkpoint(&hash)?;
        wave.extend(history::parents(&node).map(String::from));
        nodes.push((hash, node));
    }
    let mut paths = BTreeSet::new();
    for (hash, node) in &nodes {
        paths.insert(store::object_path(hash));
        song::preload(from, text(node, "root"))?;
        paths.extend(from.song_paths(text(node, "root"))?);
    }
    let missing: Vec<_> = paths.into_iter().filter(|p| !to.dir().join(p).exists()).collect();
    missing.par_iter().try_for_each(|path| {
        let data = disk::read(&from.dir().join(path)).with_context(|| format!("Missing {}", path.display()))?;
        verify(path, &data)?;
        disk::write(&to.dir().join(path), &data).map(drop)
    })?;
    Ok(missing.len())
}

/// Check that a file's content matches its name.
fn verify(path: &Path, data: &[u8]) -> Result<()> {
    let parts: Vec<_> = path.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let hash = match parts.as_slice() {
        [kind, a, b] if kind == "objects" => b.strip_suffix(".json.zst").map(|b| (format!("{a}{b}"), true)),
        [kind, a, b] if kind == "audio" => b.strip_suffix(".bin").map(|b| (format!("{a}{b}"), false)),
        _ => None,
    };
    let Some((hash, packed)) = hash.filter(|(h, _)| is_hash(h)) else {
        fail!(Invalid, "Unexpected file {}", path.display())
    };
    let found = if packed { json::digest(&store::unpack(data)?) } else { json::digest(data) };
    need!(found == hash, Invalid, "Damaged content {hash}");
    Ok(())
}

pub fn fetch(ws: &Workspace, name: &str) -> Result<Value> {
    let (name, from) = open(&ws.store, name)?;
    let theirs = from.refs()?;
    let wanted: Vec<(String, String)> = theirs
        .iter()
        .filter(|(k, _)| store::is_version(k) || k.starts_with("tag/"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let tips: Vec<&str> = wanted.iter().map(|(_, v)| v.as_str()).collect();
    let files = copy(&from, &ws.store, &tips)?;
    let prefix = format!("remote/{name}/");
    let changed = ws.store.publish(&Entry { copy: ws.name.clone(), ..Entry::new("fetch") }, |refs| {
        let before = refs.clone();
        refs.retain(|k, _| !k.starts_with(&prefix));
        for (key, hash) in &wanted {
            if key.starts_with("tag/") {
                // Like Git, never move a tag that is already here.
                refs.entry(key.clone()).or_insert_with(|| hash.clone());
            } else {
                refs.insert(format!("{prefix}{key}"), hash.clone());
            }
        }
        Ok(refs
            .iter()
            .filter(|(k, v)| before.get(*k) != Some(v))
            .map(|(k, _)| k.trim_start_matches("remote/").to_owned())
            .collect::<Vec<_>>())
    })?;
    Ok(json!({"remote": name, "files": files, "changed": changed}))
}

pub struct Push {
    pub names: Vec<String>,
    pub tags: bool,
    pub force: bool,
}

pub fn push(ws: &Workspace, name: &str, options: &Push) -> Result<Value> {
    let (name, to) = open(&ws.store, name)?;
    let refs = ws.store.refs()?;
    let mut wanted: Refs = Refs::new();
    let names = if options.names.is_empty() { vec![ws.version_in(&refs)?] } else { options.names.clone() };
    for typed in names {
        let key = if refs.contains_key(&typed) { typed.clone() } else { format!("tag/{typed}") };
        match refs.get(&key) {
            Some(hash) if typed != "HEAD" => wanted.insert(key, hash.clone()),
            _ => fail!(NotFound, "No version or tag {typed:?}"),
        };
    }
    if options.tags {
        wanted.extend(refs.iter().filter(|(k, _)| k.starts_with("tag/")).map(|(k, v)| (k.clone(), v.clone())))
    }
    let tips: Vec<&str> = wanted.values().map(String::as_str).collect();
    let files = copy(&ws.store, &to, &tips)?;
    // Publish as a working copy of the other history would, so that its song
    // files follow along or are reported as behind.
    let other = Workspace::visitor(to);
    let (moved, behind) = other.publish(&Entry { copy: other.name.clone(), ..Entry::new("push") }, |theirs| {
        let mut moved = Refs::new();
        for (key, hash) in &wanted {
            match theirs.get(key).cloned() {
                Some(old) if old == *hash => continue,
                Some(old) if key.starts_with("tag/") => {
                    need!(options.force, Refused, "The remote has another {}. Use --force to move it.", key);
                    protect(theirs, key, &old)
                }
                Some(old) if !is_ancestor(&other.store, &old, hash)? => {
                    need!(
                        options.force,
                        Stale,
                        "The remote's {key} has checkpoints you do not have. Run mvc pull {name} first."
                    );
                    protect(theirs, key, &old)
                }
                _ => {}
            }
            theirs.insert(key.clone(), hash.clone());
            moved.insert(key.clone(), hash.clone());
        }
        let first = versions(theirs).next().map(|(k, _)| k.to_owned());
        if let (false, Some(first)) = (theirs.contains_key(&theirs["HEAD"]), first) {
            theirs.insert("HEAD".into(), first);
        }
        Ok(moved)
    })?;
    let prefix = format!("remote/{name}/");
    ws.store.publish(&Entry { copy: ws.name.clone(), ..Entry::new("push") }, |refs| {
        for (key, hash) in wanted.iter().filter(|(k, _)| store::is_version(k)) {
            refs.insert(format!("{prefix}{key}"), hash.clone());
        }
        Ok(())
    })?;
    Ok(json!({"remote": name, "files": files, "pushed": moved, "behind": behind}))
}

pub fn pull(ws: &Workspace, name: &str, options: &ops::Merge) -> Result<Done> {
    fetch(ws, name)?;
    let version = ws.version()?;
    let source = format!("{name}/{version}");
    need!(
        ws.store.refs()?.contains_key(&format!("remote/{source}")),
        NotFound,
        "The remote {name} has no version {version:?}"
    );
    ops::merge_versions(ws, &[source], options)
}

/// Make a new song file with its own full history.
pub fn clone(source: &Path, file: &Path, version: Option<&str>) -> Result<Workspace> {
    let file = std::path::absolute(file)?;
    let from = Store::open(folder(source)?)?;
    need!(!file.exists() && !store_path(&file).exists(), Refused, "{} already exists", file.display());
    let theirs = from.refs()?;
    let version = version.unwrap_or(&theirs["HEAD"]).to_owned();
    need!(theirs.contains_key(&version), NotFound, "No version {version:?} in {}", from.dir().display());
    let mut refs: Refs = theirs
        .iter()
        .filter(|(k, _)| store::is_version(k) || k.starts_with("tag/") || k.starts_with("request/"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let to = Store::create(store_path(&file))?;
    let tips: Vec<&str> = refs.values().map(String::as_str).collect();
    copy(&from, &to, &tips)?;
    refs.insert("HEAD".into(), version.clone());
    for (name, hash) in versions(&theirs) {
        refs.insert(format!("remote/origin/{name}"), hash.into());
    }
    to.publish(&Entry::new("clone"), |all| {
        *all = refs;
        Ok(())
    })?;
    save(&to, &BTreeMap::from([("origin".to_owned(), from.dir().to_string_lossy().into_owned())]))?;
    let ws = Workspace::open_at(to, file, "")?;
    let tip = ws.tip()?.context("The version has no checkpoint")?;
    ws.write_song(&ws.store.root(&tip)?)?;
    ws.change(|s| s.tip = Some(tip))?;
    Ok(ws)
}

/// Write versions and tags to one file. It is a plain tar archive of a history
/// folder, so it can also be unpacked without this program.
pub fn bundle(ws: &Workspace, file: &Path, names: &[String]) -> Result<Value> {
    let refs = ws.store.refs()?;
    let mut kept: Refs = if names.is_empty() {
        refs.iter()
            .filter(|(k, _)| store::is_version(k) || k.starts_with("tag/") || k.starts_with("request/"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    } else {
        let mut kept = Refs::new();
        for name in names {
            let key = if refs.contains_key(name) { name.clone() } else { format!("tag/{name}") };
            match refs.get(&key) {
                Some(hash) if name != "HEAD" => kept.insert(key, hash.clone()),
                _ => fail!(NotFound, "No version or tag {name:?}"),
            };
        }
        kept
    };
    let here = ws.version_in(&refs)?;
    let Some(head) = versions(&kept).map(|(k, _)| k).find(|k| *k == here).or(versions(&kept).map(|(k, _)| k).next())
    else {
        fail!(Usage, "A bundle needs at least one version")
    };
    let head = head.to_owned();
    let paths = ws.store.reachable(kept.values())?;
    kept.insert("HEAD".into(), head);
    let mut archive = tar::Builder::new(vec![]);
    let mut add = |path: &str, data: &[u8]| -> Result<()> {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        Ok(archive.append_data(&mut header, path, data)?)
    };
    add("FORMAT", store::FORMAT.as_bytes())?;
    for path in &paths {
        let name = path.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/");
        add(&name, &disk::read(&ws.store.dir().join(path))?)?;
    }
    add("versions.json", &serde_json::to_vec_pretty(&kept)?)?;
    let data = archive.into_inner()?;
    disk::write(file, &data)?;
    Ok(json!({"file": file, "names": kept.len() - 1, "files": paths.len(), "bytes": data.len()}))
}

/// Read a bundle into a folder that `fetch` and `clone` can use.
pub fn unbundle(file: &Path) -> Result<tempfile::TempDir> {
    let folder = tempfile::tempdir()?;
    let mut archive =
        tar::Archive::new(fs::File::open(file).with_context(|| format!("Could not open {}", file.display()))?);
    let mut total = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry.context("Not an MVC bundle")?;
        let path = entry.path()?.into_owned();
        let name = path.to_string_lossy().replace('\\', "/");
        total += entry.size();
        need!(entry.header().entry_type().is_file(), Invalid, "Unexpected entry {name:?}");
        need!(entry.size() <= store::LIMIT && total <= 64 * store::LIMIT, Invalid, "The bundle is too large");
        let mut data = vec![];
        entry.read_to_end(&mut data)?;
        // Only known names are written, so a bundle cannot escape the folder.
        if name != "FORMAT" && name != "versions.json" {
            verify(Path::new(&name), &data)?
        }
        disk::write(&folder.path().join(&name), &data)?;
    }
    need!(folder.path().join("versions.json").exists(), Invalid, "Not an MVC bundle");
    Ok(folder)
}

/// Bring the names of a bundle in as `remote/bundle/NAME`.
pub fn import_bundle(ws: &Workspace, file: &Path, name: &str) -> Result<Value> {
    schema::name(name)?;
    need!(!remotes(&ws.store)?.contains_key(name), Refused, "{name:?} is already a remote. Use --as.");
    let folder = unbundle(file)?;
    let from = Store::open(folder.path())?;
    let theirs = from.refs()?;
    let wanted: Vec<(String, String)> = theirs
        .iter()
        .filter(|(k, _)| store::is_version(k) || k.starts_with("tag/"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let tips: Vec<&str> = wanted.iter().map(|(_, v)| v.as_str()).collect();
    let files = copy(&from, &ws.store, &tips)?;
    ws.store.publish(&Entry { copy: ws.name.clone(), ..Entry::new("bundle import") }, |refs| {
        for (key, hash) in &wanted {
            if key.starts_with("tag/") {
                refs.entry(key.clone()).or_insert_with(|| hash.clone());
            } else {
                refs.insert(format!("remote/{name}/{key}"), hash.clone());
            }
        }
        Ok(())
    })?;
    let names: Vec<_> =
        wanted.iter().filter(|(k, _)| store::is_version(k)).map(|(k, _)| format!("{name}/{k}")).collect();
    Ok(json!({"files": files, "versions": names}))
}
