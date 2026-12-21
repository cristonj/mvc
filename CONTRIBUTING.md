# Contributing

Open an issue for unclear wording, a missing rule or a file that two programs
read differently. A small example file is the most useful thing to include.

## Changing the standard

- A clarification must not make a valid file invalid.
- An addition must be optional and safe for older readers to ignore.
  [Section 10](SPEC.md#10-compatibility-and-extensions) has the full rules.
- Anything else needs a new format version and a reason that an addition cannot
  solve.

Try a new idea as an `x-` member first. It can become standard once two
implementations agree on it.

A change to a rule should update the text, the schema and at least one
conformance case together. Then run:

```sh
pip install .
python mvc.py test
```

`conformance/demo.vibe-versions` is generated. After changing
`examples/write_store.py`, delete that folder and rebuild it with its log:

```sh
python examples/write_store.py conformance/demo.vibe-versions
python mvc.py log conformance/demo.vibe-versions > conformance/demo.log.json
```
