# Working in this repository

This repository defines Music Version Control (MVC), an open format for song
history. To *use* MVC files in another project, read
[the skill](skills/music-version-control/SKILL.md) instead.

| Path | Purpose |
| --- | --- |
| `SPEC.md` | The rules. It wins over every other file. |
| `schema/` | The shape of each JSON document |
| `conformance/` | Test data for any implementation |
| `mvc.py` | Checker, reader and test runner |
| `examples/write_store.py` | Generates `conformance/demo.vibe-versions` |

Run `pip install .` once, then `python mvc.py test` after every change. It takes a
few seconds.

- Never change the strings `vibe-versions 1` and `vibe-version-log`, or make a
  valid file invalid. [Section 10](SPEC.md#10-compatibility-and-extensions) lists
  what may change.
- Change a rule in the text, the schema and a conformance case together.
- Never edit files in `demo.vibe-versions` by hand, because their names are hashes
  of their content. [CONTRIBUTING.md](CONTRIBUTING.md) has the commands to rebuild
  it.
- Do not describe MVC as ratified, adopted or an industry standard. It is a draft.
