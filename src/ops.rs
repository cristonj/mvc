//! Commands that change a song or its versions.
//!
//! Merging, reverting, picking, rebasing, updating and unstashing are all one
//! operation: a list of three-way merges that can stop at a conflict and go on.
use crate::{
    diff::{self, describe, diff},
    error::{self, Kind, fail, need},
    history::{self, is_ancestor, parents},
    json::{strings, text},
    keys,
    merge::{self, Choices, Conflict, Options, Side, merge},
    request, schema,
    store::{self, Entry, KEEP, Refs, now, protect, versions},
    workspace::Workspace,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Who is recording a checkpoint.
pub fn author(ws: &Workspace) -> Result<Value> {
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let config = config(&ws.store)?;
    let name = env("MVC_AUTHOR").or_else(|| config["author.name"].as_str().map(String::from));
    let (agent, model, thread) = (env("MVC_AGENT"), env("MVC_MODEL"), env("MVC_THREAD"));
    let mut author = if agent.is_some() || model.is_some() || thread.is_some() {
        json!({
            "kind": "producer", "thread": thread.unwrap_or_default(), "model": model.unwrap_or_default(),
            "title": agent.unwrap_or_default(),
        })
    } else {
        json!({"kind": "musician"})
    };
    if let Some(name) = name {
        author["name"] = name.into()
    }
    Ok(author)
}
/// Who made a checkpoint, for people.
pub fn author_name(author: &Value) -> String {
    for name in ["name", "title", "model"] {
        if !text(author, name).is_empty() {
            return text(author, name).into();
        }
    }
    text(author, "kind").into()
}

pub fn config(store: &store::Store) -> Result<Value> {
    Ok(match crate::store::read_side(store, "config.json")? {
        Some(v) if v.is_object() => v,
        _ => json!({}),
    })
}

/// What a command did, for its reply.
#[derive(Debug, Default, Serialize)]
pub struct Done {
    /// The new tip, if the version moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub result: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<Conflict>,
    /// Why the result cannot be recorded although nothing conflicts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Working copies that have the version checked out and need an update.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub behind: Vec<String>,
}

fn no_operation(ws: &Workspace) -> Result<()> {
    if let Some(op) = &ws.state().operation {
        fail!(
            Refused,
            "A {} is unfinished. Use mvc continue or mvc abort first.",
            op["command"].as_str().unwrap_or("command")
        )
    }
    if ws.state().bisect.is_some() {
        fail!(Refused, "A bisect is running. Use mvc bisect reset first.")
    }
    Ok(())
}
fn has_file(ws: &Workspace) -> Result<()> {
    need!(ws.file.exists(), NotFound, "{} does not exist. Use mvc restore to write it.", ws.file.display());
    Ok(())
}
fn entry(ws: &Workspace, command: &str) -> Entry {
    Entry { command: command.into(), copy: ws.name.clone(), ..Entry::default() }
}
/// Move a version only if nothing else did first.
fn advance(refs: &mut Refs, version: &str, from: Option<&str>, to: &str) -> Result<()> {
    if refs.get(version).map(String::as_str) != from {
        fail!(Stale, "{version} changed while this command ran. Try again.")
    }
    refs.insert(version.into(), to.into());
    Ok(())
}

// Commit

#[derive(Default)]
pub struct Commit {
    pub summary: String,
    pub only: Vec<String>,
    pub amend: bool,
    pub allow_empty: bool,
}

pub fn commit(ws: &Workspace, options: &Commit) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    has_file(ws)?;
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let tip = refs.get(&version).cloned();
    let Some(file) = ws.load()? else { fail!(NotFound, "{} does not exist", ws.file.display()) };
    let tip_root = tip.as_ref().map(|t| ws.store.root(t)).transpose()?;
    if ws.base(&refs)? != tip && Some(&file) != tip_root.as_ref() {
        fail!(Stale, "Another working copy added to {version}. Run mvc update to bring that in, then commit.")
    }
    let mut root = file.clone();
    if !options.only.is_empty() {
        let Some(before) = &tip_root else { fail!(Usage, "The first checkpoint holds the whole song") };
        let only = resolve_keys(ws, &[before, &file], &options.only)?;
        root = apply(ws, before, before, &file, &Options { only, ..Options::default() })?;
    }
    let changes = diff(&ws.store, tip_root.as_deref(), &root)?;
    let done = |result| Done { version: Some(version.clone()), result, id: tip.clone(), ..Done::default() };
    if changes.is_empty() && tip.is_some() && !options.amend && !options.allow_empty {
        return Ok(done("unchanged"));
    }
    let old = tip.as_ref().map(|t| ws.store.checkpoint(t)).transpose()?;
    let (before, previous) = match (&old, options.amend) {
        (Some(old), true) => (parents(old).map(String::from).collect(), text(old, "summary").to_owned()),
        (None, true) => fail!(Refused, "There is no checkpoint to amend"),
        _ => (tip.iter().cloned().collect::<Vec<_>>(), String::new()),
    };
    let summary = match (options.summary.trim(), previous, &tip) {
        ("", p, _) if !p.is_empty() => p,
        ("", _, None) => "Starting point".into(),
        ("", ..) => describe(&changes),
        (s, ..) => s.split_whitespace().collect::<Vec<_>>().join(" "),
    };
    let parents: Vec<&str> = before.iter().map(String::as_str).collect();
    let id = ws.store.record_checkpoint(&parents, &root, &author(ws)?, &summary);
    ws.store.write([id.as_str()])?;
    let (_, behind) = ws.publish(&entry(ws, if options.amend { "commit --amend" } else { "commit" }), |refs| {
        if options.amend
            && let Some(tip) = &tip
        {
            protect(refs, &version, tip)
        }
        advance(refs, &version, tip.as_deref(), &id)
    })?;
    ws.change(|s| s.tip = Some(id.clone()))?;
    Ok(Done { id: Some(id), summary, behind, ..done("committed") })
}

/// Turn typed names into keys, looking in each of these songs.
pub fn resolve_keys(ws: &Workspace, roots: &[&str], typed: &[String]) -> Result<Vec<String>> {
    typed.iter().map(|t| keys::resolve(&ws.store, roots, t)).collect()
}
/// A filtered merge that cannot conflict, because ours is one of the others.
fn apply(ws: &Workspace, base: &str, ours: &str, theirs: &str, options: &Options) -> Result<String> {
    let merged = merge(&ws.store, Some(base), ours, theirs, options)?;
    if let Some(problem) = merged.problem {
        fail!(Refused, "That part does not work on its own: {problem}")
    }
    Ok(merged.root)
}

// Moving between versions

/// What to do with unrecorded changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dirty {
    Refuse,
    Carry,
    Discard,
}

pub fn switch(ws: &Workspace, version: &str, create: Option<&str>, dirty: Dirty) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    schema::name(version)?;
    let refs = ws.store.refs()?;
    let from = ws.version_in(&refs)?;
    let start = match create {
        Some(typed) => {
            need!(!refs.contains_key(version), Refused, "There is already a version {version:?}");
            history::find(&ws.store, &refs, &from, typed)?
        }
        None => match refs.get(version) {
            Some(tip) => tip.clone(),
            None => fail!(NotFound, "No version {version:?}. Use mvc switch -c to create it."),
        },
    };
    if version == from {
        return Ok(Done { version: Some(from), id: Some(start), result: "unchanged", ..Done::default() });
    }
    if let Some(copy) = ws.user_of(version)? {
        fail!(Refused, "{version} is checked out in {}. Give each copy its own version.", copy.label())
    }
    let new = ws.store.root(&start)?;
    let clean = ws.is_clean()?;
    let old = ws.load()?;
    let mut target = new.clone();
    if !clean {
        match dirty {
            Dirty::Refuse => {
                fail!(Unsaved, "The song has unrecorded changes. Commit or stash them, or use --carry or --discard.")
            }
            Dirty::Carry => {
                let base = ws.base(&refs)?.map(|b| ws.store.root(&b)).transpose()?;
                let mine = old.clone().unwrap_or_else(|| new.clone());
                let merged = merge(&ws.store, base.as_deref(), &new, &mine, &Options::default())?;
                need!(
                    merged.conflicts.is_empty() && merged.problem.is_none(),
                    Unsaved,
                    "Your unrecorded changes conflict with {version}. Commit or stash them first."
                );
                target = merged.root;
            }
            Dirty::Discard => {}
        }
    }
    let changed = old.as_ref() != Some(&target);
    let mut entry = entry(ws, "switch");
    entry.file = old.clone().filter(|_| changed).map(|o| (o, target.clone()));
    if !ws.name.is_empty() {
        entry.version = Some((from.clone(), version.into()))
    }
    ws.store.write([target.as_str()])?;
    ws.publish(&entry, |refs| {
        if let (false, Some(old)) = (clean, &old) {
            ws.keep(refs, old, "switching")?
        }
        if create.is_some() {
            advance(refs, version, None, &start)?
        }
        if ws.name.is_empty() {
            refs.insert("HEAD".into(), version.into());
        }
        Ok(())
    })?;
    ws.change(|s| {
        s.tip = Some(start.clone());
        if !ws.name.is_empty() {
            s.version = Some(version.into())
        }
    })?;
    if changed {
        ws.write_song(&target)?
    }
    Ok(Done { version: Some(version.into()), id: Some(start), result: "switched", ..Done::default() })
}

/// Put parts of the song, or all of it, back to how a checkpoint has them.
pub fn restore(ws: &Workspace, from: &str, only: &[String]) -> Result<Done> {
    let _hold = ws.hold()?;
    let refs = ws.store.refs()?;
    let hash = history::find(&ws.store, &refs, &ws.version_in(&refs)?, from)?;
    let source = ws.store.root(&hash)?;
    let current = ws.load()?;
    let target = match (&current, only.is_empty()) {
        (Some(current), false) => {
            let only = resolve_keys(ws, &[current, &source], only)?;
            apply(ws, current, current, &source, &Options { only, ..Options::default() })?
        }
        _ => source,
    };
    if current.as_ref() == Some(&target) {
        return Ok(Done { result: "unchanged", ..Done::default() });
    }
    replace_file(ws, "restore", current.as_deref(), &target)?;
    Ok(Done { result: "restored", id: Some(hash), ..Done::default() })
}

/// Write another song to the file, keeping what was there as an undo point.
fn replace_file(ws: &Workspace, command: &str, old: Option<&str>, new: &str) -> Result<()> {
    let clean = ws.is_clean()?;
    let mut entry = entry(ws, command);
    entry.file = old.map(|o| (o.to_owned(), new.to_owned()));
    ws.store.write([new])?;
    ws.publish(&entry, |refs| match old {
        Some(old) if !clean => ws.keep(refs, old, command),
        _ => Ok(()),
    })?;
    ws.write_song(new)
}

/// Edit the song file through a function on its nested form.
pub fn edit(ws: &Workspace, command: &str, change: impl FnOnce(&mut Value) -> Result<()>) -> Result<Vec<diff::Change>> {
    let _hold = ws.hold()?;
    has_file(ws)?;
    let Some(old) = ws.load()? else { fail!(NotFound, "{} does not exist", ws.file.display()) };
    let mut song = crate::song::nested(&ws.store, &old)?;
    change(&mut song)?;
    let root = crate::song::split(&ws.store, song)?;
    let project = ws.store.part(&root, "project")?.as_object().unwrap().clone();
    let root = merge::relist(&ws.store, project)?;
    crate::song::validate(&ws.store, &root)?;
    let changes = diff(&ws.store, Some(&old), &root)?;
    if !changes.is_empty() {
        replace_file(ws, command, Some(&old), &root)?
    }
    Ok(changes)
}

pub fn reset(ws: &Workspace, to: &str, soft: bool) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let Some(tip) = refs.get(&version).cloned() else { fail!(NotFound, "{version} has no checkpoints yet") };
    let target = history::find(&ws.store, &refs, &version, to)?;
    let root = ws.store.root(&target)?;
    let old = ws.load()?;
    let clean = ws.is_clean()?;
    let mut entry = entry(ws, "reset");
    let rewrite = !soft && old.as_ref() != Some(&root);
    if rewrite {
        entry.file = old.clone().map(|o| (o, root.clone()))
    }
    let (_, behind) = ws.publish(&entry, |refs| {
        if let (true, false, Some(old)) = (rewrite, clean, &old) {
            ws.keep(refs, old, "a reset")?
        }
        if tip != target {
            protect(refs, &version, &tip)
        }
        advance(refs, &version, Some(&tip), &target)
    })?;
    ws.change(|s| s.tip = Some(target.clone()))?;
    if rewrite {
        ws.write_song(&root)?
    }
    Ok(Done { version: Some(version), id: Some(target), result: "reset", behind, ..Done::default() })
}

// Merging

/// One three-way merge, and the checkpoint it makes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Step {
    /// The song both sides started from.
    base: Option<String>,
    /// Find the base in the history of this checkpoint when the step starts,
    /// because earlier steps may have combined part of it already.
    history: Option<String>,
    theirs: String,
    /// Added as the second parent.
    parent: Option<String>,
    summary: String,
    author: Option<Value>,
    /// What to call their side.
    label: String,
    only: Vec<String>,
    except: Vec<String>,
    /// Move to this checkpoint instead of making one, if nothing was added.
    forward: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Operation {
    pub command: String,
    pub version: String,
    /// The tip and the file before the operation.
    start: Option<String>,
    file: Option<String>,
    /// The tip and its song so far.
    head: Option<String>,
    root: String,
    steps: Vec<Step>,
    choices: Value,
    prefer: Option<Value>,
    /// What was last written to the file for the person to work on.
    shown: Option<String>,
    /// Change the file only, and record nothing.
    file_only: bool,
    /// The tip that the file will be based on afterwards.
    tip: Option<String>,
    /// Name to remove once it is done, such as a stash.
    drop: Option<String>,
    /// A request to close once it is done.
    request: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Merge {
    pub summary: Option<String>,
    pub no_forward: bool,
    pub forward_only: bool,
    pub squash: bool,
    pub prefer: Option<Side>,
    pub choices: Choices,
    pub dry_run: bool,
    /// Merge into this version without checking it out.
    pub into: Option<String>,
    pub only: Vec<String>,
    /// The request that asked for this.
    pub request: Option<u64>,
}

fn choices_json(choices: &Choices) -> Value {
    choices.iter().map(|(k, v)| (k.clone(), v.to_json())).collect::<serde_json::Map<_, _>>().into()
}
fn choices_from(value: &Value) -> Choices {
    value.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), Side::from_json(v)?))).collect()
}

/// The song to merge from. Several best ancestors are merged into one first.
pub fn merge_base(store: &store::Store, a: &str, b: &str) -> Result<Option<String>> {
    fn combine(store: &store::Store, all: &[String], depth: usize) -> Result<Option<String>> {
        let Some((first, rest)) = all.split_first() else { return Ok(None) };
        let mut root = store.root(first)?;
        for next in rest {
            let bases = history::merge_bases(store, first, next)?;
            let base = if depth < 8 { combine(store, &bases, depth + 1)? } else { None };
            let options = Options { prefer: Some(Side::Base), ..Options::default() };
            root = merge(store, base.as_deref(), &root, &store.root(next)?, &options)?.root;
        }
        Ok(Some(root))
    }
    combine(store, &history::merge_bases(store, a, b)?, 0)
}

/// Repeat a change to a version that is not checked out here until nobody else
/// was faster. Nothing it depends on is on the screen, so there is nothing to ask.
pub fn while_stale<T>(ws: &Workspace, version: &str, change: impl Fn() -> Result<T>) -> Result<T> {
    let elsewhere = ws.version()? != version;
    for _ in 0..100 {
        match change() {
            Err(e) if elsewhere && error::is(&e, Kind::Stale) => {}
            result => return result,
        }
    }
    fail!(Busy, "{version} keeps changing. Try again.")
}

pub fn merge_versions(ws: &Workspace, sources: &[String], options: &Merge) -> Result<Done> {
    match (&options.into, options.request) {
        // A request looks at its approvals again each time.
        (Some(into), None) => while_stale(ws, into, || merge_once(ws, sources, options)),
        _ => merge_once(ws, sources, options),
    }
}

fn merge_once(ws: &Workspace, sources: &[String], options: &Merge) -> Result<Done> {
    let _hold = ws.hold()?;
    let refs = ws.store.refs()?;
    let here = ws.version_in(&refs)?;
    let into = options.into.clone().unwrap_or_else(|| here.clone());
    schema::name(&into)?;
    let outside = into != here;
    if !outside && !options.dry_run {
        no_operation(ws)?;
        need!(
            ws.base(&refs)?.as_ref() == refs.get(&into),
            Stale,
            "Another working copy added to {into}. Run mvc update first."
        );
        need!(ws.is_clean()?, Unsaved, "The song has unrecorded changes. Commit or stash them first.");
    }
    let Some(start) = refs.get(&into).cloned() else { fail!(NotFound, "No version {into:?} with checkpoints") };

    let mut steps = vec![];
    let mut head = start.clone();
    for source in sources {
        let theirs = history::find(&ws.store, &refs, &here, source)?;
        if is_ancestor(&ws.store, &theirs, &head)? {
            continue;
        }
        let label = history::describe(&refs, source, &theirs);
        let forward = steps.is_empty() && is_ancestor(&ws.store, &head, &theirs)?;
        need!(!options.forward_only || forward, Refused, "{into} and {label} both have new checkpoints");
        let may_forward = forward && !options.no_forward && !options.squash && options.only.is_empty();
        let theirs_root = ws.store.root(&theirs)?;
        let only = match &options.only[..] {
            [] => vec![],
            only => resolve_keys(ws, &[&ws.store.root(&head)?, &theirs_root], only)?,
        };
        steps.push(Step {
            history: Some(theirs.clone()),
            theirs: theirs_root,
            // A partial merge is not the whole of their history.
            parent: (!options.squash && only.is_empty()).then(|| theirs.clone()),
            summary: options.summary.clone().unwrap_or_else(|| match options.squash {
                true => format!("Squashed {label}"),
                false => format!("Combined {label}"),
            }),
            label,
            only,
            forward: may_forward.then(|| theirs.clone()),
            ..Step::default()
        });
        if may_forward {
            head = theirs
        }
    }
    if steps.is_empty() {
        return Ok(Done { version: Some(into), id: Some(start), result: "up_to_date", ..Done::default() });
    }
    let op = Operation {
        command: "merge".into(),
        version: into,
        root: ws.store.root(&start)?,
        file: if outside { None } else { ws.load()? },
        start: Some(start.clone()),
        head: Some(start),
        steps,
        choices: choices_json(&choice_keys(ws, &options.choices, sources, &refs)?),
        prefer: options.prefer.as_ref().map(Side::to_json),
        request: options.request,
        ..Operation::default()
    };
    if options.dry_run {
        return op.preview(ws);
    }
    op.run(ws, outside)
}

/// Resolve the names in `--resolve NAME=SIDE`.
fn choice_keys(ws: &Workspace, choices: &Choices, sources: &[String], refs: &Refs) -> Result<Choices> {
    let here = ws.version_in(refs)?;
    let mut roots = vec![];
    for name in sources.iter().chain([&here]) {
        roots.push(ws.store.root(&history::find(&ws.store, refs, &here, name)?)?)
    }
    let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
    choices.iter().map(|(k, v)| Ok((keys::resolve(&ws.store, &roots, k)?, v.clone()))).collect()
}

impl Operation {
    /// The step that is next, with the song it starts from.
    fn next(&mut self, ws: &Workspace) -> Result<Option<Step>> {
        let Some(step) = self.steps.first_mut() else { return Ok(None) };
        if let (Some(theirs), Some(head)) = (step.history.take(), &self.head) {
            step.base = merge_base(&ws.store, head, &theirs)?
        }
        Ok(Some(step.clone()))
    }
    fn options(&self, step: &Step) -> Options {
        Options {
            only: step.only.clone(),
            except: step.except.clone(),
            choices: choices_from(&self.choices),
            prefer: self.prefer.as_ref().and_then(Side::from_json),
        }
    }
    /// Keep a checkpoint for a finished step.
    fn finish_step(&mut self, ws: &Workspace, root: &str) -> Result<()> {
        let step = self.steps.remove(0);
        self.choices = json!({});
        if !self.file_only {
            if let Some(forward) = step.forward {
                self.head = Some(forward)
            } else if root != self.root || step.parent.is_some() {
                let mut parents: Vec<&str> = self.head.iter().map(String::as_str).collect();
                parents.extend(step.parent.as_deref());
                let author = match &step.author {
                    Some(author) => author.clone(),
                    None => author(ws)?,
                };
                self.head = Some(ws.store.record_checkpoint(&parents, root, &author, &step.summary));
            }
        }
        self.root = root.into();
        Ok(())
    }

    fn preview(mut self, ws: &Workspace) -> Result<Done> {
        let start = self.root.clone();
        let mut conflicts = vec![];
        let mut problem = None;
        while let Some(step) = self.next(ws)? {
            let merged = merge(&ws.store, step.base.as_deref(), &self.root, &step.theirs, &self.options(&step))?;
            conflicts.extend(merged.conflicts);
            problem = problem.or(merged.problem);
            self.finish_step(ws, &merged.root)?;
        }
        let summary = describe(&diff(&ws.store, Some(&start), &self.root)?);
        let result = if conflicts.is_empty() && problem.is_none() { "clean" } else { "conflicts" };
        Ok(Done { version: Some(self.version), summary, result, conflicts, problem, ..Done::default() })
    }

    /// Go on until a conflict or the end.
    fn run(mut self, ws: &Workspace, outside: bool) -> Result<Done> {
        while let Some(step) = self.next(ws)? {
            let merged = merge(&ws.store, step.base.as_deref(), &self.root, &step.theirs, &self.options(&step))?;
            if merged.conflicts.is_empty() && merged.problem.is_none() {
                self.finish_step(ws, &merged.root)?;
                continue;
            }
            let done = Done {
                version: Some(self.version.clone()),
                summary: step.label.clone(),
                result: "conflicts",
                conflicts: merged.conflicts,
                problem: merged.problem.clone(),
                ..Done::default()
            };
            if outside {
                return Ok(done);
            }
            self.show(ws, &merged.root, merged.problem.is_none())?;
            return Ok(done);
        }
        self.finish(ws)
    }

    /// Put an unfinished merge in the file, so it can be heard and edited.
    fn show(&mut self, ws: &Workspace, root: &str, valid: bool) -> Result<()> {
        // A song that breaks a rule would not open, so show our side instead.
        let root = if valid { root } else { &self.root };
        self.shown = Some(root.into());
        let mut tips: Vec<&str> = vec![root, &self.root];
        tips.extend(self.head.as_deref());
        // Keep the songs of the steps that are left until the end.
        let steps = self.steps.iter().flat_map(|s| s.base.iter().chain([&s.theirs]));
        tips.extend(steps.map(String::as_str));
        ws.store.write(tips)?;
        let first = ws.state().operation.is_none();
        if first && let Some(file) = &self.file {
            let clean = ws.is_clean()?;
            ws.store.publish(&entry(ws, &self.command), |refs| {
                if clean { Ok(()) } else { ws.keep(refs, file, &self.command) }
            })?;
        }
        let value = serde_json::to_value(&*self)?;
        ws.change(|s| s.operation = Some(value))?;
        ws.write_song(root)
    }

    fn finish(self, ws: &Workspace) -> Result<Done> {
        let mut done = Done { version: Some(self.version.clone()), ..Done::default() };
        let mut entry = entry(ws, &self.command);
        let here = ws.version()? == self.version;
        let before = self.shown.clone().or(self.file.clone());
        let rewrite = here && (self.file_only || self.file.is_some()) && before.as_ref() != Some(&self.root);
        if here && self.file.is_some() && self.file.as_ref() != Some(&self.root) {
            entry.file = self.file.clone().map(|f| (f, self.root.clone()))
        }
        if let (true, Some(old), Some(new)) = (self.file_only && self.tip != self.start, &self.start, &self.tip) {
            entry.base = Some((old.clone(), new.clone()))
        }
        let mut write = vec![self.root.as_str()];
        write.extend(self.head.as_deref());
        ws.store.write(write)?;
        let clean = ws.is_clean()?;
        let moved = !self.file_only && self.head != self.start;
        let linear = match (&self.start, &self.head) {
            (Some(start), Some(head)) => !moved || is_ancestor(&ws.store, start, head)?,
            _ => true,
        };
        // Requests whose music this brings in close in the same change.
        let requests = match (&self.start, &self.head) {
            (Some(start), Some(head)) if moved => request::merged(ws, &self.version, start, head, self.request)?,
            _ => vec![],
        };
        let (_, behind) = ws.publish(&entry, |refs| {
            for (name, before, after) in &requests {
                need!(refs.get(name) == Some(before), Stale, "A request changed while this command ran. Try again.");
                refs.insert(name.clone(), after.clone());
            }
            if moved && let Some(head) = &self.head {
                if let (false, Some(start)) = (linear, &self.start) {
                    protect(refs, &self.version, start)
                }
                advance(refs, &self.version, self.start.as_deref(), head)?
            }
            if self.file_only
                && self.shown.is_none()
                && !clean
                && let Some(file) = &self.file
            {
                ws.keep(refs, file, &self.command)?
            }
            if let Some(name) = &self.drop
                && let Some(hash) = refs.remove(name)
            {
                protect(refs, name, &hash)
            }
            Ok(())
        })?;
        done.behind = behind;
        if here {
            let tip = if self.file_only { self.tip.clone() } else { self.head.clone() };
            ws.change(|s| {
                s.operation = None;
                if tip.is_some() {
                    s.tip = tip
                }
            })?;
            if rewrite {
                ws.write_song(&self.root)?
            }
        }
        done.result = if moved || self.file_only { "done" } else { "unchanged" };
        if let Some(head) = self.head.filter(|_| !self.file_only) {
            done.summary = text(&*ws.store.checkpoint(&head)?, "summary").into();
            done.id = Some(head)
        }
        Ok(done)
    }

    pub fn load(ws: &Workspace) -> Result<Self> {
        match &ws.state().operation {
            Some(op) => Ok(serde_json::from_value(op.clone())?),
            None => fail!(NotFound, "Nothing is waiting for a decision"),
        }
    }
    /// The step that stopped, merged again with the answers so far.
    fn current(&self, ws: &Workspace) -> Result<merge::Merged> {
        let Some(step) = self.steps.first() else { fail!(NotFound, "Nothing is waiting for a decision") };
        merge(&ws.store, step.base.as_deref(), &self.root, &step.theirs, &self.options(step))
    }
}

/// The open conflicts, and what the merge is about.
pub fn conflicts(ws: &Workspace) -> Result<Value> {
    let op = Operation::load(ws)?;
    let merged = op.current(ws)?;
    Ok(json!({
        "command": op.command, "version": op.version, "theirs": op.steps[0].label,
        "steps_left": op.steps.len(), "conflicts": merged.conflicts, "problem": merged.problem,
        "settled": op.choices, "edited": !ws.holds(op.shown.as_deref().unwrap_or(&op.root))?,
    }))
}

/// Answer conflicts. `all` answers every open one.
pub fn resolve(ws: &Workspace, answers: &[(String, Side)], all: Option<Side>) -> Result<Value> {
    {
        let _hold = ws.hold()?;
        let mut op = Operation::load(ws)?;
        let before = op.current(ws)?;
        let mut choices = choices_from(&op.choices);
        let theirs = op.steps[0].theirs.clone();
        for (typed, side) in answers {
            let exact = before.conflicts.iter().find(|c| c.key == *typed || c.label == *typed);
            let key = match exact {
                Some(c) => c.key.clone(),
                None => keys::resolve(&ws.store, &[&op.root, &theirs], typed)?,
            };
            let matches: Vec<_> = before.conflicts.iter().filter(|c| keys::covers(&key, &c.key)).collect();
            need!(
                !matches.is_empty() || choices.keys().any(|k| keys::covers(&key, k)),
                NotFound,
                "No open conflict at {typed:?}. See mvc conflicts."
            );
            let name = side.to_json();
            let name = name.as_str().unwrap_or("value");
            if let Some(c) = matches.iter().find(|c| !c.choices.contains(&name)) {
                fail!(Usage, "{:?} accepts {}, not {name}", c.label, c.choices.join(", "))
            }
            choices.retain(|k, _| !keys::covers(&key, k));
            choices.insert(key, side.clone());
        }
        if let Some(side) = all {
            let name = side.to_json();
            for c in &before.conflicts {
                if c.choices.contains(&name.as_str().unwrap_or("value")) {
                    choices.entry(c.key.clone()).or_insert_with(|| side.clone());
                }
            }
        }
        op.choices = choices_json(&choices);
        let after = op.current(ws)?;
        let shown = op.shown.clone().unwrap_or_else(|| op.root.clone());
        let mut root = if after.problem.is_none() { after.root } else { op.root.clone() };
        // Keep what the person changed in the file while deciding.
        if !ws.holds(&shown)?
            && let Some(file) = ws.load()?
        {
            let options = Options { prefer: Some(Side::Ours), ..Options::default() };
            op.shown = Some(root.clone());
            root = merge(&ws.store, Some(&shown), &file, &root, &options)?.root;
        } else {
            op.shown = Some(root.clone())
        }
        ws.store.write([root.as_str(), op.shown.as_deref().unwrap_or(&root)])?;
        let value = serde_json::to_value(&op)?;
        ws.change(|s| s.operation = Some(value))?;
        ws.write_song(&root)?;
    }
    conflicts(ws)
}

/// Finish the current step with the answers and any edits to the file.
pub fn proceed(ws: &Workspace, use_file: bool) -> Result<Done> {
    let _hold = ws.hold()?;
    let mut op = Operation::load(ws)?;
    let merged = op.current(ws)?;
    let shown = op.shown.clone().unwrap_or_else(|| op.root.clone());
    let edited = !ws.holds(&shown)?;
    if !use_file && (!merged.conflicts.is_empty() || (merged.problem.is_some() && !edited)) {
        return Ok(Done {
            version: Some(op.version.clone()),
            summary: op.steps[0].label.clone(),
            result: "conflicts",
            conflicts: merged.conflicts,
            problem: merged.problem,
            ..Done::default()
        });
    }
    let root = match ws.load()? {
        Some(file) if edited || use_file => file,
        _ => merged.root,
    };
    op.shown = Some(ws.load()?.unwrap_or(shown));
    op.finish_step(ws, &root)?;
    op.run(ws, false)
}

/// Give up on an operation and put the file back.
pub fn abort(ws: &Workspace) -> Result<Done> {
    let _hold = ws.hold()?;
    let op = Operation::load(ws)?;
    let current = ws.load()?;
    if let Some(file) = &op.file
        && current.as_ref() != Some(file)
    {
        // Edits made while deciding stay recoverable.
        let edited = match &op.shown {
            Some(shown) => !ws.holds(shown)?,
            None => false,
        };
        if let Some(current) = &current {
            ws.store.write([current.as_str()])?
        }
        ws.store.publish(&entry(ws, "abort"), |refs| match (&current, edited) {
            (Some(c), true) => ws.keep(refs, c, "an abort"),
            _ => Ok(()),
        })?;
        ws.write_song(file)?;
    }
    ws.change(|s| s.operation = None)?;
    Ok(Done { version: Some(op.version), id: op.start, result: "aborted", ..Done::default() })
}

/// Bring checkpoints that other copies added into this file.
pub fn update(ws: &Workspace, prefer: Option<Side>) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let Some(tip) = refs.get(&version).cloned() else { fail!(NotFound, "{version} has no checkpoints yet") };
    let base = ws.base(&refs)?;
    if base.as_ref() == Some(&tip) {
        ws.change(|s| s.tip = Some(tip.clone()))?;
        return Ok(Done { version: Some(version), id: Some(tip), result: "up_to_date", ..Done::default() });
    }
    let file = ws.load()?;
    let theirs = ws.store.root(&tip)?;
    let op = Operation {
        command: "update".into(),
        version,
        start: base.clone(),
        head: base.clone(),
        root: file.clone().unwrap_or_else(|| theirs.clone()),
        file,
        steps: vec![Step {
            base: base.map(|b| ws.store.root(&b)).transpose()?,
            theirs,
            label: "the other working copies".into(),
            ..Step::default()
        }],
        choices: json!({}),
        prefer: prefer.map(|p| p.to_json()),
        file_only: true,
        tip: Some(tip),
        ..Operation::default()
    };
    op.run(ws, false)
}

// Replaying checkpoints

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Replay {
    Pick,
    Revert,
}

pub struct Replayed {
    pub only: Vec<String>,
    pub mainline: usize,
    pub no_commit: bool,
    pub prefer: Option<Side>,
    pub summary: Option<String>,
}

pub fn replay(ws: &Workspace, how: Replay, typed: &[String], options: &Replayed) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let Some(start) = refs.get(&version).cloned() else { fail!(NotFound, "{version} has no checkpoints yet") };
    need!(
        ws.base(&refs)?.as_deref() == Some(&start),
        Stale,
        "Another working copy added to {version}. Run mvc update first."
    );
    if !options.no_commit {
        need!(ws.is_clean()?, Unsaved, "The song has unrecorded changes. Commit or stash them first.");
    }
    let mut hashes = vec![];
    for name in typed {
        match name.split_once("..") {
            Some((from, to)) => {
                let from = history::find(&ws.store, &refs, &version, from)?;
                let to = history::find(&ws.store, &refs, &version, if to.is_empty() { "HEAD" } else { to })?;
                let mut range: Vec<_> =
                    history::list(&ws.store, [to.as_str()], &[from], true)?.into_iter().map(|n| n.0).collect();
                // Pick the oldest first, and revert the newest first.
                if how == Replay::Pick {
                    range.reverse()
                }
                hashes.extend(range)
            }
            None => hashes.push(history::find(&ws.store, &refs, &version, name)?),
        }
    }
    let mut steps = vec![];
    for hash in hashes {
        let node = ws.store.checkpoint(&hash)?;
        let before = match parents(&node).nth(options.mainline.saturating_sub(1)) {
            Some(p) => ws.store.root(p)?,
            None if how == Replay::Revert => {
                fail!(Refused, "{} is the first checkpoint and cannot be reverted", &hash[..8])
            }
            None => fail!(Refused, "{} has no parent {} to compare with", &hash[..8], options.mainline),
        };
        let after = ws.store.root(&hash)?;
        let only = resolve_keys(ws, &[&before, &after], &options.only)?;
        let old = text(&node, "summary");
        steps.push(match how {
            Replay::Pick => Step {
                base: Some(before),
                theirs: after,
                summary: options.summary.clone().unwrap_or_else(|| old.into()),
                author: Some(node["author"].clone()),
                label: format!("{} {old}", &hash[..8]),
                only,
                ..Step::default()
            },
            Replay::Revert => Step {
                base: Some(after),
                theirs: before,
                summary: options.summary.clone().unwrap_or_else(|| {
                    let old = if old.is_empty() { &hash[..8] } else { old };
                    format!("Reverted: {old}")
                }),
                label: format!("the song before {}", &hash[..8]),
                only,
                ..Step::default()
            },
        });
    }
    let tip_now = start.clone();
    let file = ws.load()?;
    let root = match (&file, options.no_commit) {
        (Some(file), true) => file.clone(),
        _ => ws.store.root(&start)?,
    };
    let op = Operation {
        command: if how == Replay::Pick { "cherry-pick" } else { "revert" }.into(),
        version,
        root,
        file,
        start: Some(start.clone()),
        head: Some(start),
        steps,
        choices: json!({}),
        prefer: options.prefer.as_ref().map(Side::to_json),
        file_only: options.no_commit,
        tip: options.no_commit.then(|| tip_now.clone()),
        ..Operation::default()
    };
    op.run(ws, false)
}

pub fn rebase(ws: &Workspace, onto: &str, prefer: Option<Side>) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    let refs = ws.store.refs()?;
    let version = ws.version_in(&refs)?;
    let Some(start) = refs.get(&version).cloned() else { fail!(NotFound, "{version} has no checkpoints yet") };
    need!(
        ws.base(&refs)?.as_deref() == Some(&start),
        Stale,
        "Another working copy added to {version}. Run mvc update first."
    );
    need!(ws.is_clean()?, Unsaved, "The song has unrecorded changes. Commit or stash them first.");
    let target = history::find(&ws.store, &refs, &version, onto)?;
    if is_ancestor(&ws.store, &target, &start)? {
        return Ok(Done { version: Some(version), id: Some(start), result: "up_to_date", ..Done::default() });
    }
    let bases = history::merge_bases(&ws.store, &start, &target)?;
    let mut nodes = history::list(&ws.store, [start.as_str()], std::slice::from_ref(&target), false)?;
    nodes.reverse();
    // Merges are left out, as in Git. Their changes come from the other side.
    let mut steps = vec![];
    for (hash, node) in nodes {
        let all: Vec<&str> = parents(&node).collect();
        let [parent] = all.as_slice() else {
            need!(
                !all.is_empty(),
                Refused,
                "{version} and {onto} share no history, so there is nothing to rebase onto"
            );
            continue;
        };
        steps.push(Step {
            base: Some(ws.store.root(parent)?),
            theirs: text(&node, "root").into(),
            summary: text(&node, "summary").into(),
            author: Some(node["author"].clone()),
            label: format!("{} {}", &hash[..8], text(&node, "summary")),
            ..Step::default()
        });
    }
    need!(!bases.is_empty(), Refused, "{version} and {onto} share no history");
    let op = Operation {
        command: "rebase".into(),
        version,
        root: ws.store.root(&target)?,
        file: ws.load()?,
        start: Some(start),
        head: Some(target),
        steps,
        choices: json!({}),
        prefer: prefer.map(|p| p.to_json()),
        ..Operation::default()
    };
    op.run(ws, false)
}

// Stash

pub fn stash_push(ws: &Workspace, summary: &str, only: &[String]) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    has_file(ws)?;
    let refs = ws.store.refs()?;
    let Some(base) = ws.base(&refs)? else { fail!(NotFound, "Commit the song once before using a stash") };
    let clean = ws.store.root(&base)?;
    let Some(file) = ws.load()? else { fail!(NotFound, "{} does not exist", ws.file.display()) };
    let (kept, rest) = if only.is_empty() {
        (file.clone(), clean.clone())
    } else {
        let only = resolve_keys(ws, &[&clean, &file], only)?;
        let kept = apply(ws, &clean, &clean, &file, &Options { only: only.clone(), ..Options::default() })?;
        (kept, apply(ws, &clean, &clean, &file, &Options { except: only, ..Options::default() })?)
    };
    let changes = diff(&ws.store, Some(&clean), &kept)?;
    if changes.is_empty() {
        return Ok(Done { result: "unchanged", ..Done::default() });
    }
    let summary = if summary.is_empty() { describe(&changes) } else { summary.to_owned() };
    let id = ws.store.record_checkpoint(&[&base], &kept, &author(ws)?, &summary);
    ws.store.write([id.as_str(), rest.as_str()])?;
    let mut entry = entry(ws, "stash");
    entry.file = Some((file, rest.clone()));
    let name = ws.store.publish(&entry, |refs| {
        let last = store::names(refs, "stash/").filter_map(|(k, _)| k.parse::<u64>().ok()).max().unwrap_or(0);
        let name = format!("stash/{}", last + 1);
        refs.insert(name.clone(), id.clone());
        Ok(name)
    })?;
    ws.write_song(&rest)?;
    Ok(Done { id: Some(id), version: Some(name), summary, result: "stashed", ..Done::default() })
}

fn stash_name(refs: &Refs, typed: Option<&str>) -> Result<String> {
    let last = store::names(refs, "stash/").filter_map(|(k, _)| k.parse::<u64>().ok()).max();
    let name = match (typed, last) {
        (Some(t), _) => format!("stash/{}", t.trim_start_matches("stash/")),
        (None, Some(n)) => format!("stash/{n}"),
        (None, None) => fail!(NotFound, "There is no stash"),
    };
    need!(refs.contains_key(&name), NotFound, "No {name}");
    Ok(name)
}

pub fn stash_apply(ws: &Workspace, typed: Option<&str>, pop: bool, prefer: Option<Side>) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    has_file(ws)?;
    let refs = ws.store.refs()?;
    let name = stash_name(&refs, typed)?;
    let node = ws.store.checkpoint(&refs[&name])?;
    let base = parents(&node).next().map(|p| ws.store.root(p)).transpose()?;
    let Some(file) = ws.load()? else { fail!(NotFound, "{} does not exist", ws.file.display()) };
    let op = Operation {
        command: "stash".into(),
        version: ws.version_in(&refs)?,
        root: file.clone(),
        file: Some(file),
        steps: vec![Step { base, theirs: text(&node, "root").into(), label: name.clone(), ..Step::default() }],
        choices: json!({}),
        prefer: prefer.map(|p| p.to_json()),
        file_only: true,
        start: ws.base(&refs)?,
        tip: ws.base(&refs)?,
        drop: pop.then_some(name),
        ..Operation::default()
    };
    op.run(ws, false)
}

pub fn stash_drop(ws: &Workspace, typed: Option<&str>) -> Result<Done> {
    let name = ws.store.publish(&entry(ws, "stash drop"), |refs| {
        let name = stash_name(refs, typed)?;
        if let Some(hash) = refs.remove(&name) {
            protect(refs, &name, &hash)
        }
        Ok(name)
    })?;
    Ok(Done { version: Some(name), result: "dropped", ..Done::default() })
}

// Undo

/// Undoable changes and undone changes of this working copy, latest last.
fn stacks(ws: &Workspace) -> Result<(Vec<Value>, Vec<Value>)> {
    let (mut done, mut undone): (Vec<Value>, Vec<Value>) = (vec![], vec![]);
    for row in ws.store.journal()? {
        if text(&row, "copy") != ws.name {
            continue;
        }
        let find = |all: &[Value], id: &str| all.iter().position(|r| text(r, "id") == id);
        match (text(&row, "command"), text(&row, "reverses")) {
            ("undo", id) if !id.is_empty() => {
                if let Some(i) = find(&done, id) {
                    undone.push(done.remove(i))
                }
            }
            ("redo", id) if !id.is_empty() => {
                if let Some(i) = find(&undone, id) {
                    done.push(undone.remove(i))
                }
            }
            _ => {
                undone.clear();
                done.push(row)
            }
        }
    }
    Ok((done, undone))
}

/// Reverse the last change of this working copy, or repeat one undone.
pub fn undo(ws: &Workspace, redo: bool, id: Option<&str>) -> Result<Done> {
    let _hold = ws.hold()?;
    no_operation(ws)?;
    let (done, undone) = stacks(ws)?;
    let all = if redo { undone } else { done };
    let row = match id {
        Some(id) => all.iter().rev().find(|r| id.len() >= 4 && text(r, "id").starts_with(id)),
        None => all.last(),
    };
    let Some(row) = row else { fail!(NotFound, "There is nothing to {}", if redo { "redo" } else { "undo" }) };
    let (from, to) = if redo { (0, 1) } else { (1, 0) };
    let to_index = to;
    let command = text(row, "command");
    let file = row.get("file").map(|f| (f[from].as_str().unwrap_or_default(), f[to].as_str().unwrap_or_default()));
    if let Some((from, _)) = file {
        need!(ws.holds(from)?, Unsaved, "The song changed after that {command}. Commit or stash your changes first.")
    }
    let mut entry = entry(ws, if redo { "redo" } else { "undo" });
    entry.reverses = Some(text(row, "id").into());
    entry.version = row
        .get("version")
        .map(|v| (v[from].as_str().unwrap_or_default().to_owned(), v[to].as_str().unwrap_or_default().to_owned()));
    let mut version = ws.version()?;
    let ((), behind) = ws.publish(&entry, |refs| {
        for (name, change) in row["names"].as_object().into_iter().flatten() {
            let (old, new) = (change[from].as_str(), change[to].as_str());
            need!(
                refs.get(name).map(String::as_str) == old,
                Stale,
                "{name} changed after that {command}, so it cannot be {} on its own",
                if redo { "redone" } else { "undone" }
            );
            match new {
                Some(new) => refs.insert(name.clone(), new.into()),
                None => refs.remove(name),
            };
            if let Some(old) = old.filter(|_| name != "HEAD") {
                protect(refs, name, old)
            }
        }
        need!(
            refs.contains_key(&refs["HEAD"]),
            Refused,
            "The first checkpoint cannot be undone. Delete the history folder to start over."
        );
        Ok(())
    })?;
    if let Some((_, to)) = &entry.version {
        version = to.clone()
    }
    let named = version.clone();
    let after = ws.store.refs()?;
    let version_now = if ws.name.is_empty() { after["HEAD"].clone() } else { named };
    let tip = after.get(&version_now).cloned();
    let based = row.get("base").and_then(|b| b[to_index].as_str()).map(String::from).or_else(|| tip.clone());
    ws.change(|s| {
        s.tip = based;
        if !ws.name.is_empty() {
            s.version = Some(version_now.clone())
        }
    })?;
    if let Some((_, to)) = file {
        ws.write_song(to)?
    }
    Ok(Done {
        version: Some(version_now),
        id: tip,
        summary: command.into(),
        result: if redo { "redone" } else { "undone" },
        behind,
        ..Done::default()
    })
}

// Versions and tags

pub fn create_name(ws: &Workspace, name: &str, at: &str, tag: bool, force: bool) -> Result<Done> {
    schema::name(name)?;
    let refs = ws.store.refs()?;
    let hash = history::find(&ws.store, &refs, &ws.version_in(&refs)?, at)?;
    let full = if tag { format!("tag/{name}") } else { name.to_owned() };
    let twin = if tag { name.to_owned() } else { format!("tag/{name}") };
    need!(!refs.contains_key(&twin), Refused, "A version and a tag cannot share the name {name:?}");
    if force && !tag {
        need!(ws.version_in(&refs)? != name, Refused, "Use mvc reset to move the version you have checked out");
    }
    let (_, behind) = ws.publish(&entry(ws, if tag { "tag" } else { "branch" }), |refs| {
        if let Some(old) = refs.insert(full.clone(), hash.clone())
            && old != hash
        {
            need!(force, Refused, "{name:?} already exists. Use --force to move it.");
            protect(refs, &full, &old)
        }
        Ok(())
    })?;
    Ok(Done { version: Some(name.into()), id: Some(hash), result: "created", behind, ..Done::default() })
}

/// Fail if a version is in use, before anything that would delete it.
pub fn not_in_use(ws: &Workspace, name: &str) -> Result<()> {
    let refs = ws.store.refs()?;
    need!(ws.version_in(&refs)? != name && refs["HEAD"] != name, Refused, "{name:?} is checked out");
    if let Some(copy) = ws.user_of(name)? {
        fail!(Refused, "{name:?} is checked out in {}. Run mvc work remove first.", copy.label())
    }
    Ok(())
}

pub fn delete_version(ws: &Workspace, name: &str, force: bool) -> Result<Done> {
    let refs = ws.store.refs()?;
    let Some(hash) = refs.get(name).filter(|_| store::is_version(name)).cloned() else {
        fail!(NotFound, "No version {name:?}")
    };
    not_in_use(ws, name)?;
    let mut merged = false;
    for (other, tip) in versions(&refs).filter(|(k, _)| *k != name) {
        merged = merged || other != name && is_ancestor(&ws.store, &hash, tip)?;
    }
    need!(
        merged || force,
        Refused,
        "{name:?} has checkpoints that no other version has. Use --force to delete it. It can be recovered for 30 days."
    );
    ws.store.publish(&entry(ws, "branch --delete"), |refs| {
        need!(refs.remove(name).as_ref() == Some(&hash), Stale, "{name} changed while this command ran. Try again.");
        refs.insert(format!("deleted/{}/{}/{name}", now(), crate::json::new_id()), hash.clone());
        Ok(())
    })?;
    Ok(Done { version: Some(name.into()), id: Some(hash), result: "deleted", ..Done::default() })
}

/// Bring back the most recently deleted version with this name.
pub fn recover_version(ws: &Workspace, name: &str, new_name: Option<&str>) -> Result<Done> {
    let target = new_name.unwrap_or(name);
    schema::name(target)?;
    let hash = ws.store.publish(&entry(ws, "branch --recover"), |refs| {
        need!(!refs.contains_key(target), Refused, "There is already a version {target:?}");
        let found = store::names(refs, "deleted/")
            .filter(|(k, _)| k.splitn(3, '/').nth(2) == Some(name))
            .max_by_key(|(k, _)| k.split('/').next().and_then(|t| t.parse::<u64>().ok()))
            .map(|(k, v)| (format!("deleted/{k}"), v.to_owned()));
        let Some((full, hash)) = found else { fail!(NotFound, "No deleted version {name:?}") };
        refs.remove(&full);
        refs.insert(target.into(), hash.clone());
        Ok(hash)
    })?;
    Ok(Done { version: Some(target.into()), id: Some(hash), result: "recovered", ..Done::default() })
}

pub fn rename_version(ws: &Workspace, from: &str, to: &str) -> Result<Done> {
    let _hold = ws.hold()?;
    schema::name(to)?;
    if let Some(copy) = ws.user_of(from)?
        && !copy.name.is_empty()
    {
        fail!(Refused, "{from:?} is checked out in {}. Rename it there.", copy.label())
    }
    let mine = ws.version()? == from;
    let mut entry = entry(ws, "branch --rename");
    if mine && !ws.name.is_empty() {
        entry.version = Some((from.into(), to.into()))
    }
    let hash = ws.store.publish(&entry, |refs| {
        need!(
            !refs.contains_key(to) && !refs.contains_key(&format!("tag/{to}")),
            Refused,
            "The name {to:?} is already used"
        );
        let Some(hash) = refs.remove(from) else { fail!(NotFound, "No version {from:?}") };
        refs.insert(to.into(), hash.clone());
        if refs["HEAD"] == from {
            refs.insert("HEAD".into(), to.into());
        }
        Ok(hash)
    })?;
    if mine && !ws.name.is_empty() {
        ws.change(|s| s.version = Some(to.into()))?
    }
    Ok(Done { version: Some(to.into()), id: Some(hash), result: "renamed", ..Done::default() })
}

pub fn delete_tag(ws: &Workspace, name: &str) -> Result<Done> {
    let hash = ws.store.publish(&entry(ws, "tag --delete"), |refs| match refs.remove(&format!("tag/{name}")) {
        Some(hash) => {
            protect(refs, name, &hash);
            Ok(hash)
        }
        None => fail!(NotFound, "No tag {name:?}"),
    })?;
    Ok(Done { version: Some(name.into()), id: Some(hash), result: "deleted", ..Done::default() })
}

/// Forget names that have expired, then remove what nothing reaches.
pub fn collect(ws: &Workspace, days: u64, dry_run: bool) -> Result<Value> {
    let before = now().saturating_sub(days * KEEP / 30);
    // Songs that an unfinished operation needs are protected by their age.
    let count = if dry_run {
        0
    } else {
        ws.store.publish(&entry(ws, "gc"), |refs| {
            let old = refs.len();
            refs.retain(|k, _| {
                let time = k.strip_prefix("deleted/").or_else(|| k.strip_prefix("undo/"));
                time.and_then(|k| k.split('/').next()?.parse::<u64>().ok()).is_none_or(|t| t >= before)
            });
            Ok(old - refs.len())
        })?
    };
    for copy in ws.copies()? {
        need!(copy.state().operation.is_none() || days > 0, Refused, "{} has an unfinished merge", copy.label())
    }
    let (files, bytes) = ws.store.collect(days * KEEP / 30, dry_run)?;
    Ok(json!({"names": count, "files": files, "bytes": bytes, "dry_run": dry_run}))
}

/// Every recording that a song uses, for a quick count.
pub fn recordings(ws: &Workspace, root: &str) -> Result<usize> {
    Ok(strings(&*ws.store.part(root, "project")?, "samples").collect::<HashSet<_>>().len())
}
