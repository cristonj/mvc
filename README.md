# Music Version Control

MVC is an open standard for the history of a song: every checkpoint, version and
merge, stored as plain files that any music software can read and write.

[Specification](SPEC.md) · [Schemas](schema) · [Conformance suite](conformance) · [For agents](#for-agents) · [Contributing](CONTRIBUTING.md)

> **Draft 1.** Implemented in one studio, [Vibe](https://github.com/cristonj/Vibe-DAW).
> Not reviewed or adopted by a standards body. See [Status](#status).

```mermaid
gitGraph
  commit id: "Starting point" tag: "First mix"
  branch "Brighter hook"
  commit id: "Added a melody"
  checkout main
  commit id: "Raised the tempo to 104"
  merge "Brighter hook" id: "Combined Brighter hook"
```

Git tracks lines of text. MVC tracks what musicians edit: tracks, clips, notes,
automation and lyrics. Each keeps a stable identity, so software can compare and
combine two versions of a song even after its parts have moved.

## Two formats

| | Log | Store |
| --- | --- | --- |
| **What it is** | One JSON file | A folder beside the song |
| **What it holds** | Who changed what, and when | Every checkpoint in full, with recordings |
| **Use it to** | Show, search or report on a history | Restore, compare, branch and combine |
| **What you need** | A JSON parser | JSON, SHA-256 and Zstandard |

Start with the log unless you need to open the music itself.

## Quick start

Python 3.10 or later. Run these in a checkout of this repository.

```console
$ pip install .

$ mvc check conformance/demo.vibe-versions
valid store: 6 checkpoints, 2 versions, 1 tag, 20 objects, 1 recording

$ mvc history conformance/demo.vibe-versions
00fb92ba  2026-12-21 20:12  musician  Removed Tape  (Main)
a5641730  2026-12-21 20:09  musician  Combined Brighter hook
6bfbeaf8  2026-12-21 20:07  musician  Raised the tempo to 104
e749e187  2026-12-21 20:05  producer  Added a melody  (Brighter hook)
c55e5b16  2026-12-21 20:00  musician  Starting point  (tag: First mix)
```

| Command | Result |
| --- | --- |
| `mvc check PATH` | Validates a store or a log |
| `mvc history PATH` | Lists checkpoints, newest first |
| `mvc show STORE [NAME]` | Prints one checkpoint and its whole song as JSON. NAME is a version, tag or hash. |
| `mvc log STORE` | Derives the log of a store |

None of these commands change a store.

To read a log in your own software, index the checkpoints and follow the first
parent. This reads `mvc log conformance/demo.vibe-versions > history.json` and
prints the current version, newest first.

```python
import json

log = json.load(open("history.json", encoding="utf-8"))
nodes = {node["id"]: node for node in log["checkpoints"]}
tip = log["branches"].get(log["current"])
while tip:
    node = nodes[tip]
    changed = [f"{t['op']} {t['id']}" for t in node["tracks"]]
    print(node["time"], node["author"], *node["song_keys"], *changed)
    tip = next(iter(node["parents"]), None)
```

[examples/write_store.py](examples/write_store.py) goes the other way and writes
the demo store from scratch, including a merge and a recording.

## For agents

Copy [skills/music-version-control](skills/music-version-control) into your
agent's skills folder, such as `~/.claude/skills` or `~/.agents/skills`. It
teaches an agent to recognize a song history, answer questions about it and
avoid damaging it.

From Python, `import mvc` gives the same functions as the command line:

```python
import mvc

store = mvc.Store("conformance/demo.vibe-versions")
store.check()                          # raises mvc.Invalid if anything is wrong
song = store.show("Brighter hook")["song"]
print(song["bpm"], [track["name"] for track in song["tracks"]])
```

An agent working on this repository starts with [AGENTS.md](AGENTS.md).

## Implement it

1. Pick a role from [section 2](SPEC.md#2-conformance): log reader, log writer,
   store reader or store writer.
2. Run your code against the [conformance suite](conformance). The cases are JSON
   files, so they work in any language.
3. If you write files, run `mvc check` on your output.
4. Open an issue to be added to the [list of implementations](SPEC.md#12-implementations).

## Status

Draft 1 is complete enough to implement. The two file formats it describes are
frozen: files written today will stay valid. The text, schemas and suite may
still be clarified.

Version 1.0 needs a second independent implementation that passes the suite, and
no open questions about reading or writing the formats.

## License

[MIT](LICENSE)
