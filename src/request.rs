//! Requests to combine one version into another, with comments and reviews.
//!
//! A request is a chain of checkpoints under `request/N`. Each one holds a
//! `request` member that says what happened, so the discussion travels with the
//! store and cannot be changed unnoticed. See section 7.1 of the specification.
use crate::{
    diff::{self, Change},
    error::{fail, need},
    history,
    json::{strings, text},
    keys,
    merge::Conflict,
    ops::{self, Done, Merge},
    store::{self, Entry, Refs},
    workspace::Workspace,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct Request {
    pub number: u64,
    pub state: &'static str,
    pub title: String,
    pub body: String,
    pub from: String,
    pub into: String,
    /// The checkpoint under review.
    pub head: String,
    /// The head has moved since the last event, because the version did.
    pub outdated: bool,
    pub author: Value,
    pub time: String,
    /// Each reviewer's latest review of the current head.
    pub reviews: BTreeMap<String, String>,
    /// Everything that happened, oldest first.
    pub events: Vec<Value>,
}

/// A checkpoint that records one event of a request.
fn event(ws: &Workspace, before: Option<&str>, head: &str, what: Value) -> Result<String> {
    let mut parents: Vec<&str> = before.into_iter().collect();
    parents.push(head);
    let summary = format!("Request {}", text(&what, "event"));
    let node = ws.store.record_checkpoint(&parents, &ws.store.root(head)?, &ops::author(ws)?, &summary);
    let mut node = (*ws.store.get(&node)?).clone();
    node["request"] = what;
    Ok(ws.store.put(node))
}

pub fn read(ws: &Workspace, refs: &Refs, number: u64) -> Result<Request> {
    let Some(tip) = refs.get(&format!("request/{number}")) else { fail!(NotFound, "No request {number}") };
    let mut chain = vec![];
    let mut next = Some(tip.clone());
    while let Some(hash) = next {
        let node = ws.store.checkpoint(&hash)?;
        let Some(what) = node.get("request").filter(|r| r.is_object()) else {
            fail!(Invalid, "Request {number} is damaged")
        };
        // The first event has only the head as its parent.
        let parents: Vec<&str> = strings(&node, "parents").collect();
        next = (parents.len() > 1).then(|| parents[0].to_owned());
        let mut row = what.clone();
        row["id"] = hash.clone().into();
        row["time"] = node["time"].clone();
        row["author"] = node["author"].clone();
        row["head"] = (*parents.last().unwrap_or(&"")).into();
        chain.push(row);
        need!(chain.len() < 100_000, Invalid, "Request {number} is damaged");
    }
    chain.reverse();
    let first = &chain[0];
    let mut r = Request {
        number,
        state: "open",
        title: String::new(),
        body: String::new(),
        from: text(first, "from").into(),
        into: text(first, "into").into(),
        head: String::new(),
        outdated: false,
        author: first["author"].clone(),
        time: text(first, "time").into(),
        reviews: BTreeMap::new(),
        events: vec![],
    };
    for row in &chain {
        if text(row, "head") != r.head {
            // A review is about the music that was heard.
            r.reviews.clear();
            r.head = text(row, "head").into()
        }
        match text(row, "event") {
            "opened" | "edited" => {
                if let Some(title) = row.get("title").and_then(Value::as_str) {
                    r.title = title.into()
                }
                if let Some(body) = row.get("body").and_then(Value::as_str) {
                    r.body = body.into()
                }
                if let Some(into) = row.get("into").and_then(Value::as_str) {
                    r.into = into.into()
                }
            }
            "reviewed" => {
                r.reviews.insert(ops::author_name(&row["author"]), text(row, "verdict").into());
            }
            "closed" => r.state = "closed",
            "reopened" => r.state = "open",
            "merged" => r.state = "merged",
            _ => {}
        }
    }
    r.outdated = r.state == "open" && refs.get(&r.from).is_some_and(|tip| *tip != r.head);
    r.events = chain;
    Ok(r)
}

pub fn all(ws: &Workspace, state: Option<&str>) -> Result<Vec<Request>> {
    let refs = ws.store.refs()?;
    let mut numbers: Vec<u64> = store::names(&refs, "request/").filter_map(|(k, _)| k.parse().ok()).collect();
    numbers.sort_by(|a, b| b.cmp(a));
    let mut found = vec![];
    for number in numbers {
        let request = read(ws, &refs, number)?;
        if state.is_none_or(|s| s == request.state) {
            found.push(request)
        }
    }
    Ok(found)
}

pub fn create(ws: &Workspace, from: Option<&str>, into: &str, title: &str, body: &str) -> Result<Request> {
    let refs = ws.store.refs()?;
    let here = ws.version_in(&refs)?;
    let from = from.unwrap_or(&here);
    need!(from != into, Usage, "A request combines one version into another. Name the source with --from.");
    let (Some(head), Some(base)) = (refs.get(from), refs.get(into)) else {
        fail!(NotFound, "{from:?} and {into:?} must both be versions with checkpoints")
    };
    need!(!history::is_ancestor(&ws.store, head, base)?, Refused, "{into} already has everything in {from}");
    for request in all(ws, Some("open"))? {
        need!(request.from != from || request.into != into, Refused, "Request {} already asks for this", request.number)
    }
    let title = match title.trim() {
        "" => text(&*ws.store.checkpoint(head)?, "summary").to_owned(),
        t => t.to_owned(),
    };
    let what = json!({"event": "opened", "from": from, "into": into, "title": title, "body": body});
    let id = event(ws, None, head, what)?;
    ws.store.write([id.as_str()])?;
    let number = ws.store.publish(&entry(ws, "pr create"), |refs| {
        let last = store::names(refs, "request/").filter_map(|(k, _)| k.parse::<u64>().ok()).max().unwrap_or(0);
        refs.insert(format!("request/{}", last + 1), id.clone());
        Ok(last + 1)
    })?;
    read(ws, &ws.store.refs()?, number)
}

fn entry(ws: &Workspace, command: &str) -> Entry {
    Entry { command: command.into(), copy: ws.name.clone(), ..Entry::default() }
}

/// Add an event. Another reviewer may add one at the same time, so try again
/// on top of theirs.
pub fn act(ws: &Workspace, number: u64, what: Value) -> Result<Request> {
    let kind = text(&what, "event").to_owned();
    for _ in 0..50 {
        let refs = ws.store.refs()?;
        let request = read(ws, &refs, number)?;
        match (kind.as_str(), request.state) {
            ("reopened", "closed") | ("commented", _) | ("edited" | "reviewed" | "closed" | "updated", "open") => {}
            (_, state) => fail!(Refused, "Request {number} is {state}"),
        }
        let name = format!("request/{number}");
        let before = refs[&name].clone();
        // An open request follows its version until that is deleted.
        let head = match refs.get(&request.from) {
            Some(tip) if request.state == "open" || kind == "reopened" => tip.clone(),
            _ => request.head.clone(),
        };
        let id = event(ws, Some(&before), &head, what.clone())?;
        ws.store.write([id.as_str()])?;
        let done = ws.store.publish(&entry(ws, &format!("pr {kind}")), |refs| {
            if refs.get(&name) != Some(&before) {
                return Ok(false);
            }
            refs.insert(name.clone(), id.clone());
            Ok(true)
        })?;
        if done {
            return read(ws, &ws.store.refs()?, number);
        }
    }
    fail!(Busy, "Request {number} keeps changing. Try again.")
}

/// The place a comment is about, as a key.
pub fn place(ws: &Workspace, request: &Request, typed: &str) -> Result<String> {
    keys::resolve(&ws.store, &[&ws.store.root(&request.head)?], typed)
}

/// What the request would change, measured from the shared history.
pub fn changes(ws: &Workspace, request: &Request) -> Result<Vec<Change>> {
    let refs = ws.store.refs()?;
    let head = refs.get(&request.from).filter(|_| request.state == "open").unwrap_or(&request.head);
    let base = match (request.state, refs.get(&request.into)) {
        ("merged", _) => {
            let merged = request.events.iter().find(|e| e["event"] == "merged");
            match merged.and_then(|e| e["onto"].as_str()) {
                Some(onto) => ops::merge_base(&ws.store, onto, head)?,
                None => None,
            }
        }
        (_, Some(into)) => ops::merge_base(&ws.store, into, head)?,
        _ => None,
    };
    diff::diff(&ws.store, base.as_deref(), &ws.store.root(head)?)
}

/// Conflicts that a merge would have now.
pub fn check(ws: &Workspace, request: &Request) -> Result<(Vec<Conflict>, Option<String>)> {
    let options = Merge { into: Some(request.into.clone()), dry_run: true, ..Merge::default() };
    let done = ops::merge_versions(ws, &[source(ws, request)?], &options)?;
    Ok((done.conflicts, done.problem))
}
fn source(ws: &Workspace, request: &Request) -> Result<String> {
    Ok(if ws.store.refs()?.contains_key(&request.from) { request.from.clone() } else { request.head.clone() })
}

pub struct MergeRequest {
    pub merge: Merge,
    pub delete_version: bool,
    pub force: bool,
}

pub fn merge(ws: &Workspace, number: u64, options: &MergeRequest) -> Result<Done> {
    let into = read(ws, &ws.store.refs()?, number)?.into;
    ops::while_stale(ws, &into, || try_merge(ws, number, options))
}

fn try_merge(ws: &Workspace, number: u64, options: &MergeRequest) -> Result<Done> {
    let refs = ws.store.refs()?;
    let request = read(ws, &refs, number)?;
    need!(request.state == "open", Refused, "Request {number} is {}", request.state);
    let needed = ops::config(&ws.store)?["require_approvals"].as_u64().unwrap_or(0) as usize;
    // Reviews of older music do not count for the current head.
    let reviews = if request.outdated { BTreeMap::new() } else { request.reviews.clone() };
    let approved = reviews.values().filter(|v| *v == "approved").count();
    if !options.force {
        if let Some((who, _)) = reviews.iter().find(|(_, v)| *v == "changes") {
            fail!(Refused, "{who} asked for changes. Get a new review, or use --force.")
        }
        need!(
            approved >= needed,
            Refused,
            "Request {number} has {approved} of {needed} approvals for its latest music"
        );
    }
    if options.delete_version {
        ops::not_in_use(ws, &request.from)?
    }
    let mut merge = options.merge.clone();
    merge.into = Some(request.into.clone());
    merge.no_forward = !merge.squash;
    merge.request = Some(number);
    merge.summary.get_or_insert(format!("{} (request {number})", request.title));
    // Name the checkpoint, because the version may move on after the reviews
    // were counted.
    let head = refs.get(&request.from).unwrap_or(&request.head).clone();
    let done = ops::merge_versions(ws, &[head], &merge)?;
    if options.delete_version && !merge.dry_run && done.result != "conflicts" {
        ops::delete_version(ws, &request.from, true)?;
    }
    Ok(done)
}

/// Close the open requests that a merge completes: the one it was made for, and
/// any other whose music is now in the target. Returns each reference with its
/// old and new value.
pub fn merged(
    ws: &Workspace,
    into: &str,
    start: &str,
    head: &str,
    number: Option<u64>,
) -> Result<Vec<(String, String, String)>> {
    let refs = ws.store.refs()?;
    let mut done = vec![];
    for request in all(ws, Some("open"))? {
        let source = refs.get(&request.from).unwrap_or(&request.head);
        let included = request.into == into && history::is_ancestor(&ws.store, source, head)?;
        if included || number == Some(request.number) {
            let name = format!("request/{}", request.number);
            let what = json!({"event": "merged", "onto": start, "result": head});
            let id = event(ws, Some(&refs[&name]), source, what)?;
            done.push((name.clone(), refs[&name].clone(), id))
        }
    }
    Ok(done)
}
