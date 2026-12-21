# Working in this repository

This repository defines Music Version Control (MVC), an open format for song
history, and holds the `mvc` command. To *use* MVC in another project, read
[the skill](skills/music-version-control/SKILL.md) instead.

| Path | Purpose |
| --- | --- |
| `SPEC.md` | The rules. It wins over every other file. |
| `schema/` | The shape of each JSON document. Compiled into `mvc`. |
| `conformance/` | Test data for any implementation |
| `src/store.rs` | Objects, names, the lock and the journal |
| `src/song.rs` | `.vibe` files to stored songs and back |
| `src/merge.rs` | The one three-way merge behind every combining command |
| `src/ops.rs` | Commands that change a version or a song file |
| `src/workspace.rs` | Song files and working copies |
| `src/cli/` | Arguments, dispatch and output |
| `tests/` | The suite, and the program run as people run it |
| `examples/write_store.rs` | Generates `conformance/demo.vibe-versions` |
| `examples/bench.rs` | Compares `mvc` with Git |

Run the test for what you changed, such as `cargo test --test merge`, and before
you finish:

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

## Rules

- Never change the strings `vibe-versions 1` and `vibe-version-log`, or make a
  valid file invalid. [Section 10](SPEC.md#10-compatibility-and-extensions) lists
  what may change.
- Change a rule in the text, the schema and a conformance case together.
- Never edit files in `demo.vibe-versions` by hand, because their names are hashes
  of their content. [CONTRIBUTING.md](CONTRIBUTING.md) has the commands to rebuild
  it.
- The roots in `conformance/songs.json` come from Vibe. If one stops matching, the
  code is wrong, not the file.
- Do not enable `preserve_order` or `arbitrary_precision` in `serde_json`. The
  canonical encoding depends on their absence.
- Change names only through `Store::publish` or `Store::transact`, and return an
  error from the closure if what you relied on has changed.
- A command must leave the history and the song file usable if it stops at any
  line. Write content first, then names, then the song file.
- Do not describe MVC as ratified, adopted or an industry standard. It is a draft.
