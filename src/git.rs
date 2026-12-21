//! Portable song backups. Git transports a snapshot, while MVC owns the music.
//! A checkout stays separate from the live workspace so a pull cannot replace a take.
use crate::{Store, Workspace};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Output},
};

const HELP: &str = "\
mvc git init [DIR]                 Start a backup repository
mvc --song PATH git save [-m MSG]  Commit one clean song, its versions and tags
mvc git status                     Inspect the backup checkout
mvc git pull                       Fast-forward the checkout
mvc git push                       Push the current branch to origin
mvc git login                      Sign in using GitHub CLI
mvc git create [NAME]              Create a private GitHub origin (default vibeprojects)
mvc git pr list|create|view|checkout|merge [OPTIONS]

Run save in a separate Git checkout. It includes recordings and checkpoint
metadata. Only push or a GitHub command contacts a remote for publication.";

fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"] {
        cmd.env_remove(key);
    }
    cmd.current_dir(root).arg("--literal-pathspecs");
    cmd
}

fn output(cmd: &mut Command) -> Result<Output> {
    let result = cmd.output().with_context(|| format!("Could not run {:?}", cmd.get_program()))?;
    ensure!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr).trim());
    Ok(result)
}

fn invoke(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().with_context(|| format!("Could not run {:?}", cmd.get_program()))?;
    ensure!(status.success(), "{:?} exited with {status}", cmd.get_program());
    Ok(())
}

/// Forward GitHub review flags to gh without putting credentials in MVC.
pub fn run(args: &[String]) -> Result<()> {
    let cwd = Path::new(".");
    let mut gh = Command::new("gh");
    let tail = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            println!("{HELP}");
            Ok(())
        }
        Some("init") if tail.len() <= 1 => invoke(git(cwd).args(["init", "-b", "main", "--"]).args(tail)),
        Some("status") if tail.is_empty() => invoke(git(cwd).args(["status", "--short", "--branch"])),
        Some("pull") if tail.is_empty() => invoke(git(cwd).args(["pull", "--ff-only"])),
        Some("push") if tail.is_empty() => invoke(git(cwd).args(["push", "-u", "origin", "HEAD"])),
        Some("login") if tail.is_empty() => invoke(gh.args(["auth", "login", "--web", "--git-protocol", "https"])),
        Some("create") if tail.len() <= 1 => {
            let name = tail.first().map_or("vibeprojects", String::as_str);
            ensure!(
                !name.starts_with(['-', '.'])
                    && !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "Use a repository name"
            );
            output(git(cwd).args(["rev-parse", "--show-toplevel"]))?;
            ensure!(
                !git(cwd).args(["remote", "get-url", "origin"]).output()?.status.success(),
                "This checkout already has an origin"
            );
            invoke(gh.args(["repo", "create", name, "--private", "--source=.", "--remote=origin"]))
        }
        Some("pr")
            if matches!(tail.first().map(String::as_str), Some("list" | "create" | "view" | "checkout" | "merge")) =>
        {
            invoke(gh.arg("pr").args(tail))
        }
        Some("save") => {
            let message = match tail {
                [] => None,
                [flag, msg] if flag == "-m" || flag == "--message" => Some(msg.as_str()),
                _ => bail!("{HELP}"),
            };
            let root = String::from_utf8(output(git(cwd).args(["rev-parse", "--show-toplevel"]))?.stdout)?;
            save(Path::new(root.trim_end()), &Workspace::find(None::<&Path>)?, message)
        }
        _ => bail!("{HELP}"),
    }
}

fn save(root: &Path, ws: &Workspace, message: Option<&str>) -> Result<()> {
    let root = root.canonicalize()?;
    ensure!(
        !ws.file.canonicalize()?.starts_with(&root) && !ws.store.dir().canonicalize()?.starts_with(&root),
        "Choose a backup repository separate from the live song"
    );
    ensure!(ws.tip()?.is_some() && ws.is_clean()?, "Commit the song in MVC before saving to Git");
    snapshot(&root, &ws.store, &ws.version()?, message)
}

// Read immutable checkpoints, never the working file that may be changing as
// we copy it. A parallel workspace can have a different version from HEAD.
fn snapshot(root: &Path, store: &Store, version: &str, message: Option<&str>) -> Result<()> {
    let mut refs = store.refs()?;
    ensure!(!version.contains('/') && version != "HEAD" && refs.contains_key(version), "Unknown version");
    refs.insert("HEAD".into(), version.into());
    refs.retain(|key, _| !key.contains('/') || key.starts_with("tag/"));
    let tips = refs.iter().filter(|(k, _)| *k != "HEAD").map(|(_, v)| v.as_str());
    let graph = store.walk(tips.clone())?;
    let head = graph.get(&refs[version]).context("Missing checkpoint")?;
    let song_id = head["root"].as_str().context("Missing song")?;
    let song = store.get(song_id)?;
    let stem = song["name"].as_str().unwrap_or("Untitled");
    let (origin, _) = graph
        .iter()
        .filter(|(_, node)| node["parents"].as_array().is_some_and(Vec::is_empty))
        .max_by_key(|(hash, node)| (node["time"].as_str(), *hash))
        .context("Missing song origin")?;
    let suffix = format!("-{}", &origin[..16]);
    let slug = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let slug = if slug.is_empty() { "untitled" } else { &slug[..slug.len().min(42)] };
    let mut dir = format!("song-{slug}{suffix}");
    if git(root).args(["rev-parse", "--verify", "HEAD"]).output()?.status.success() {
        let entries = output(git(root).args(["ls-tree", "-d", "--name-only", "HEAD"]))?;
        if let Some(existing) = String::from_utf8_lossy(&entries.stdout).lines().find(|s| {
            s.starts_with("song-") && s.ends_with(&suffix) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        }) {
            dir = existing.to_owned();
        }
    }
    let dest = root.join(&dir);
    ensure!(!dest.is_symlink(), "Linked backup directory");
    let status = output(git(root).args(["status", "--porcelain", "--untracked-files=all", "--", &dir]))?;
    ensure!(status.stdout.is_empty(), "The backup folder has local changes");
    let paths = store.reachable(tips)?;
    // Build from a fresh directory so no lock, private journal, unrelated file
    // or symlink from a previous checkout can enter the commit.
    let tmp = tempfile::tempdir_in(root)?;
    let folder = tmp.path().join(&dir);
    let history = folder.join("song.vibe-versions");
    fs::create_dir_all(&history)?;
    if dest.exists() {
        let prior = output(git(root).args(["show", &format!("HEAD:{dir}/song.vibe-versions/versions.json")]))?;
        let old: BTreeMap<String, String> = serde_json::from_slice(&prior.stdout)?;
        for (key, hash) in old {
            if key == "HEAD" {
                continue;
            }
            let new = refs.get(&key).with_context(|| format!("Merge the backed-up {key} before saving"))?;
            ensure!(
                new == &hash || store.walk([new.as_str()])?.contains_key(&hash),
                "Merge the backed-up {key} before saving"
            );
        }
    }
    fs::write(folder.join(".gitattributes"), "* -text\n*.bin binary\n*.zst binary\n")?;
    fs::write(folder.join(".gitignore"), "/song.vibe-versions/.lock\n")?;
    fs::write(folder.join("song.vibe"), crate::song::export(store, song_id)?)?;
    for path in paths.iter().map(|p| p.as_path()).chain([Path::new("FORMAT")]) {
        let src = store.dir().join(path);
        ensure!(src.symlink_metadata()?.is_file(), "Missing or linked history file");
        let target = history.join(path);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(src, target)?;
    }
    fs::write(history.join("versions.json"), serde_json::to_vec(&refs)?)?;
    let log = crate::log::derive(&crate::Store::open(&history)?)?;
    fs::write(folder.join("history.json"), serde_json::to_vec(&log)?)?;
    if history.join(".lock").try_exists()? {
        fs::remove_file(history.join(".lock"))?;
    }
    let staged = || {
        let mut cmd = git(root);
        cmd.env("GIT_WORK_TREE", tmp.path());
        cmd
    };
    output(staged().args(["add", "-f", "--", &dir]))?;
    if output(staged().args(["diff", "--cached", "--name-only", "--", &dir]))?.stdout.is_empty() {
        println!("Already saved");
        return Ok(());
    }
    let default = format!("Save {}", stem.replace(['\n', '\r'], " "));
    if let Err(err) = output(staged().args(["commit", "--only", "-m", message.unwrap_or(&default), "--", &dir])) {
        output(git(root).args(["reset", "-q", "--", &dir]))?;
        return Err(err);
    }
    output(git(root).args(["restore", "--worktree", "--", &dir]))?;
    println!("Saved {dir}");
    Ok(())
}

#[test]
fn backup_preserves_the_index_and_excludes_recovery_refs() -> Result<()> {
    let demo = Store::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("conformance/demo.vibe-versions"))?;
    let repo = tempfile::tempdir()?;
    let dir = repo.path();
    output(git(dir).args(["init", "-q"]))?;
    output(git(dir).args(["config", "user.name", "Test"]))?;
    output(git(dir).args(["config", "user.email", "test@localhost"]))?;
    fs::write(dir.join("unrelated"), "unrelated")?;
    output(git(dir).args(["add", "unrelated"]))?;
    snapshot(dir, &demo, "Brighter hook", None)?;
    snapshot(dir, &demo, "Brighter hook", None)?;
    assert_eq!(String::from_utf8(output(git(dir).args(["rev-list", "--count", "HEAD"]))?.stdout)?.trim(), "1");
    assert_eq!(
        String::from_utf8(output(git(dir).args(["diff", "--cached", "--name-only"]))?.stdout)?.trim(),
        "unrelated"
    );
    let folder = String::from_utf8(output(git(dir).args(["ls-tree", "-d", "--name-only", "HEAD"]))?.stdout)?;
    let copy = Store::open(dir.join(folder.trim()).join("song.vibe-versions"))?;
    let refs = copy.refs()?;
    assert_eq!(refs["HEAD"], "Brighter hook");
    assert!(refs.contains_key("tag/First mix"));
    assert!(!refs.keys().any(|s| s.starts_with("deleted/")));
    Ok(())
}
