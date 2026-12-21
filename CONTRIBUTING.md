# Contributing

Open an issue for unclear wording, a missing rule or a file that two programs
read differently. A small example file is the most useful thing to include.

For a wrong merge, include both versions as a bundle: `mvc bundle create
problem.mvcbundle A B`. A bundle holds whole songs and their recordings, so use a
small song you can share.

## Changing the code

[AGENTS.md](AGENTS.md) says where things are and what must stay true. Before you
open a pull request, run:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

If you change something for speed, include numbers from before and after:

```sh
cargo build --release
cargo run --release --example bench
```

## Changing the standard

- A clarification must not make a valid file invalid.
- An addition must be optional and safe for older readers to ignore.
  [Section 10](SPEC.md#10-compatibility-and-extensions) has the full rules.
- Anything else needs a new format version and a reason that an addition cannot
  solve.

Try a new idea as an `x-` member first. It can become standard once two
implementations agree on it.

A change to a rule should update the text, the schema and at least one
conformance case together.

`conformance/demo.vibe-versions` is generated. After changing
`examples/write_store.rs`, delete that folder and rebuild it with its log:

```sh
cargo run --example write_store conformance/demo.vibe-versions
cargo run -- --song conformance/demo.vibe-versions log --portable > conformance/demo.log.json
```
