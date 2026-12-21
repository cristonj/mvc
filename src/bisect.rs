//! Find the checkpoint where something went wrong, by listening to a few.
use crate::{
    error::{fail, need},
    history,
    json::text,
    store::Entry,
    workspace::Workspace,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};

fn strings(state: &Value, name: &str) -> Vec<String> {
    crate::json::strings(state, name).map(String::from).collect()
}

/// Begin with a checkpoint that sounds wrong and one that sounds right.
pub fn start(ws: &Workspace, bad: &str, good: &[String]) -> Result<Value> {
    {
        let _hold = ws.hold()?;
        need!(ws.state().bisect.is_none(), Refused, "A bisect is running. Use mvc bisect reset first.");
        need!(ws.state().operation.is_none(), Refused, "Finish the current merge first");
        need!(ws.is_clean()?, Unsaved, "The song has unrecorded changes. Commit or stash them first.");
        let bad = ws.find_checkpoint(bad)?;
        let good = good.iter().map(|g| ws.find_checkpoint(g)).collect::<Result<Vec<_>>>()?;
        for g in &good {
            need!(history::is_ancestor(&ws.store, g, &bad)?, Usage, "{} did not lead to {}", &g[..8], &bad[..8])
        }
        ws.change(|s| s.bisect = Some(json!({"bad": bad, "good": good, "skip": []})))?;
    }
    next(ws)
}

/// Record a verdict on the checkpoint being tested.
pub fn mark(ws: &Workspace, verdict: &str, typed: Option<&str>) -> Result<Value> {
    {
        let _hold = ws.hold()?;
        let Some(mut state) = ws.state().bisect.clone() else { fail!(NotFound, "No bisect is running") };
        let hash = match typed {
            Some(t) => ws.find_checkpoint(t)?,
            None => state["testing"].as_str().context("Nothing is being tested")?.to_owned(),
        };
        match verdict {
            "bad" => state["bad"] = hash.into(),
            list => state[list].as_array_mut().context("Damaged bisect state")?.push(hash.into()),
        }
        ws.change(|s| s.bisect = Some(state))?;
    }
    next(ws)
}

/// Put the next checkpoint to test in the file, or report the first bad one.
fn next(ws: &Workspace) -> Result<Value> {
    let _hold = ws.hold()?;
    let Some(mut state) = ws.state().bisect.clone() else { fail!(NotFound, "No bisect is running") };
    let bad = text(&state, "bad").to_owned();
    let (found, left) = history::halve(&ws.store, &bad, &strings(&state, "good"), &strings(&state, "skip"))?;
    let hash = found.clone().unwrap_or_else(|| bad.clone());
    let node = ws.store.checkpoint(&hash)?;
    state["testing"] = hash.clone().into();
    ws.change(|s| s.bisect = Some(state.clone()))?;
    ws.write_song(text(&node, "root"))?;
    // Skipped checkpoints next to the answer leave it open.
    let certain = left <= 1;
    Ok(json!({
        "result": if found.is_some() { "testing" } else { "found" },
        "id": hash, "summary": node["summary"], "time": node["time"], "author": node["author"],
        "left": left, "steps": usize::BITS - left.saturating_sub(1).leading_zeros(), "certain": found.is_some() || certain,
    }))
}

/// Stop, and put the version's own song back.
pub fn reset(ws: &Workspace) -> Result<()> {
    let _hold = ws.hold()?;
    let Some(state) = ws.state().bisect.clone() else { fail!(NotFound, "No bisect is running") };
    let shown = ws.store.root(text(&state, "testing"))?;
    let refs = ws.store.refs()?;
    let tip = ws.base(&refs)?.context("The version has no checkpoint")?;
    if !ws.holds(&shown)?
        && let Some(file) = ws.load()?
    {
        ws.store.write([file.as_str()])?;
        ws.store.publish(&Entry::new("bisect reset"), |refs| ws.keep(refs, &file, "the end of a bisect"))?;
    }
    ws.write_song(&ws.store.root(&tip)?)?;
    ws.change(|s| s.bisect = None)
}

/// Test every step with a command. Exit code 0 is good, 125 skips, others are bad.
pub fn run(ws: &Workspace, command: &[String]) -> Result<Value> {
    let Some((program, args)) = command.split_first() else { fail!(Usage, "Name a command to run") };
    loop {
        let testing = ws.state().bisect.as_ref().map(|s| text(s, "testing").to_owned());
        let status = std::process::Command::new(program)
            .args(args)
            .env("MVC_SONG", &ws.file)
            .env("MVC_CHECKPOINT", testing.unwrap_or_default())
            .stdout(std::process::Stdio::null())
            .status()
            .with_context(|| format!("Could not run {program}"))?;
        let verdict = match status.code() {
            Some(0) => "good",
            Some(125) => "skip",
            Some(126 | 127) | None => fail!(Refused, "{program} could not test the song: {status}"),
            _ => "bad",
        };
        let result = mark(ws, verdict, None)?;
        if result["result"] == "found" {
            return Ok(result);
        }
    }
}
