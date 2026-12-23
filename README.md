<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img src="assets/logo.svg" width="160" alt="MVC">
</picture>

# Music Version Control

MVC is a draft open standard for song history. The `mvc` command and Rust
library let people and agents work on separate versions of a song and combine
their changes to tracks, clips and notes.

[Commands](#commands) · [Work in parallel](#work-in-parallel) · [For agents](#for-agents) · [Specification](SPEC.md) · [Conformance suite](conformance) · [Contributing](CONTRIBUTING.md)

```mermaid
gitGraph
  commit id: "Starting point" tag: "First mix"
  branch "Brighter hook"
  commit id: "Added a melody"
  checkout main
  commit id: "Raised the tempo to 104"
  merge "Brighter hook" id: "Combined Brighter hook"
```

Git sees a song as one long line of text, so any two edits conflict. MVC gives
tracks, clips and cues stable identities. If one person moves a clip and another
changes its notes, both edits survive. If both change the same note, you get a
question about that note.

## Install

You need [Rust](https://rustup.rs) 1.89 or later.

```sh
cargo install --locked --git https://github.com/cristonj/mvc
```

`mvc` is one program and works offline, on the `.vibe` songs that
[Vibe](https://github.com/cristonj/Vibe-DAW) saves. The two share one history.
Only `mvc git` needs more: Git, and the GitHub CLI for GitHub.

## Quick start

In a checkout of this repository, copy the demo song and change it. For a song of
your own, begin with `mvc init Song.vibe`.

```console
$ mvc clone conformance/demo.vibe-versions Tinsel.vibe

$ mvc switch -c "Slower hook"
Now on Slower hook

$ mvc set bpm 88
~ tempo  104 to 88

$ mvc add note "Velvet keys/Hook" "A5 5 0.5 0.6"
+ Velvet keys / Hook / A5 at beat 5  0.5 beats, velocity 0.6

$ mvc commit -m "Slowed the hook down"
[Slower hook 113991f3] Slowed the hook down
```

Meanwhile, `Main` moves on. Tempo now differs on both sides, so the merge asks
about it. The new note is already in.

```console
$ mvc switch Main
$ mvc set bpm 112
$ mvc commit -m "Faster"
$ mvc merge "Slower hook"
1 conflict with Slower hook
! tempo  changed on both sides
    ours:   112
    theirs: 88

$ mvc resolve bpm --value 100
$ mvc continue
[Main b0a17536] Combined Slower hook

$ mvc log --graph -n 4
*  b0a17536  2026-12-21 22:55  musician  Combined Slower hook  (Main)
|\
* |  1a13f39b  2026-12-21 22:55  musician  Faster
| *  113991f3  2026-12-21 22:55  musician  Slowed the hook down  (Slower hook)
|/
*  00fb92ba  2026-12-21 20:12  musician  Removed Tape
```

`mvc undo` takes back the last change, whichever command made it.

## Commands

A **version** is what Git calls a branch, and a **checkpoint** is a commit. Name a
checkpoint by version, tag, hash or `HEAD`, and count back with `~`, as in
`HEAD~2`. Name part of a song by track, clip and value, as in
`"Velvet keys/Hook/notes"`.

| To | Use |
| --- | --- |
| Start or copy a history | `init`, `clone` |
| Record changes, or only some of them | `status`, `diff`, `commit`, `commit --only "Bass"`, `commit --amend` |
| Look back | `log`, `show`, `blame`, `outline`, `journal` |
| Try something else | `switch`, `branch`, `tag`, `stash` |
| Combine | `merge`, `merge --only "Drums"`, `cherry-pick`, `rebase` |
| Settle conflicts | `conflicts`, `resolve`, `continue`, `abort` |
| Go back | `undo`, `redo`, `restore`, `revert`, `reset`, `branch --recover` |
| Find what broke the mix | `bisect` |
| Work side by side | `work`, `update`, `pr` |
| Share | `remote`, `fetch`, `pull`, `push`, `bundle` |
| Back up to Git and GitHub | `git` |
| Edit a song without a studio | `get`, `set`, `add`, `rm`, `mv`, `export` |
| Look after a history | `check`, `gc`, `config` |
| Write scripts | `--json`, `batch`, `completions` |

`mvc help COMMAND` explains each one. These differ from Git:

- **Nothing you recorded is lost by accident.** Deleted versions, replaced
  checkpoints and discarded edits can be recovered for 30 days.
- **There is no staging area.** `commit --only` records part of a song.
- **A conflict is a musical question.** Answer with either side, the original, a
  new value, or `--both`, which keeps the other clip muted on an alternates track.
  The song stays playable while you decide.

## Work in parallel

`mvc work add` gives each person or agent their own file and version, on one
shared history. Keep a list of things to fix outside MVC for now. Once a
change is ready, open a request to review it. This example starts with
`Song.vibe` on `Main`.

```sh
mvc work add bass                                   # writes Song.bass.vibe
mvc -S Song.bass.vibe add track Bass --sound bass
mvc -S Song.bass.vibe add clip Bass --name Line --notes "F1 0 2" "C2 2 2"
mvc -S Song.bass.vibe commit -m "Added a bass line"
mvc -S Song.bass.vibe pr create --title "Bass"

mvc pr show 1
mvc pr comment 1 --on "Bass/Line" -b "Does the second note fit the chords?"
mvc export Listen.vibe --from bass
# Open Listen.vibe in your studio and compare it with Song.vibe.
mvc pr review 1 --approve
mvc pr merge 1
```

Any number of processes can use a history at once. Each change to it happens
completely or not at all, and a command that lost a race says so instead of
overwriting. The [tests](tests/parallel.rs) have eight agents edit, commit and
merge at the same moment.

An approval counts only for the reviewed checkpoint. If the source version changes,
listen again before approving. After a merge, `mvc pr show 1 --json` gives the
resulting checkpoint in the `merged` event's `result` field.

Requests live in the shared store. `mvc clone` and `mvc bundle create` without
a list of versions include the discussion. `mvc fetch`, `mvc bundle import`
and `mvc git save` leave it out. `mvc git pr` works with separate GitHub pull
requests.

## Speed

Both programs with their default settings, each command as its own process, on a
song with 24 MIDI tracks and four recordings (11.4 MB) after 30 edits:

| Task | mvc | Git |
| --- | ---: | ---: |
| First checkpoint | 811 ms | **590 ms** |
| Status after an edit | 69 ms | **44 ms** |
| Commit an edit | **99 ms** | 620 ms |
| Status without changes | **20 ms** | 51 ms |
| List the history | **33 ms** | 56 ms |
| List what each checkpoint changed | **69 ms** | 4999 ms |
| Show an old change | **38 ms** | 121 ms |
| Switch versions | **124 ms** | 167 ms |
| Merge separate changes | **150 ms** | conflict |
| Size of the history | **8.3 MB** | 281.1 MB, or 32.5 MB after `git gc` |

Git is ahead in two rows. `mvc` stores each part of a song as its own file and
flushes it to the disk before naming it, so the first checkpoint writes hundreds
of files. And after an edit, `mvc status` reads the music to tell you what
changed, where Git says only that the file did.

Measured on Windows 11 with a Core i5-8600K, an SSD and Git 2.47. Run
`cargo run --release --example bench Song.vibe` after `cargo build --release` to
try a song of yours.

## For agents

Copy [skills/music-version-control](skills/music-version-control) into your
agent’s skills folder. Claude Code uses the `skills` folder inside `.claude`.
Other agents can use the `skills` folder inside `.agents`. The skill
teaches an agent to recognize a song history, work on it in parallel with others
and avoid damaging it.

Every command takes `--json` and prints one JSON value. Exit codes tell what to do
next:

| Code | Meaning |
| ---: | --- |
| 0 | Done |
| 1 | Failed. `error.kind` and `error.message` say why. |
| 2 | The command was typed wrong |
| 3 | A merge needs decisions, listed in `conflicts` |
| 4 | Someone else was first. Run `mvc update` if asked, then try again. |

`--agent`, `--model` and `--thread`, or `MVC_AGENT`, `MVC_MODEL` and `MVC_THREAD`,
record who did the work. An agent working on this repository starts with
[AGENTS.md](AGENTS.md).

## Use it from Rust

The command is a thin layer over the `mvc` library.

```rust
let song = mvc::Workspace::find(Some("Song.vibe"))?;
let tip = song.tip()?.expect("a checkpoint");
for change in mvc::diff::diff(&song.store, None, &song.store.root(&tip)?)? {
    println!("{} {}", change.label, change.detail());
}
```

## Implement it

MVC defines two formats. Start with the log unless you need to open the music
itself.

| | Log | Store |
| --- | --- | --- |
| **What it is** | One JSON file | A folder beside the song |
| **What it holds** | Who changed what, and when | Every checkpoint in full, with recordings |
| **Use it to** | Show, search or report on a history | Restore, compare, branch and combine |
| **What you need** | A JSON parser | JSON, SHA-256 and Zstandard |

1. Pick a role from [section 2](SPEC.md#2-conformance): log reader, log writer,
   store reader or store writer.
2. Run your code against the [conformance suite](conformance). The cases are JSON
   files, so they work in any language.
3. If you write files, run `mvc check` on your output.
4. Open an issue to be added to the [list of implementations](SPEC.md#12-implementations).

`mvc log --portable` writes a log. [examples/write_store.rs](examples/write_store.rs)
writes the demo store from scratch, with a merge and a recording, in about 170
lines that use nothing from this library.

## Status

Draft 1 is complete enough to implement. The two file formats it describes are
frozen: files written today will stay valid. The text, schemas and suite may
still be clarified.

Version 1.0 needs a second independent implementation that passes the suite, and
no open questions about reading or writing the formats.

`mvc` 0.1 is new. Options and JSON members may still change before 1.0. Save the
song in your studio before running a command that changes its file, and reopen it
afterwards, because a studio does not notice changes from outside.

See the [changelog](CHANGELOG.md) for what is new, and [report a security
problem](SECURITY.md) in private.

## License

Anyone can implement MVC. The [MIT License](LICENSE) covers the code,
specification, JSON Schemas and conformance files.
