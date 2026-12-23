# Music Version Control (MVC)

**Draft 1**, 21 December 2026

This draft defines two formats: the **MVC store**, version 1, and the **MVC
log**, version 1. It has not been reviewed or adopted by a standards body, and
details may change before a 1.0 release. Section 10 says what will not change.

The words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as defined in
RFC 2119 and RFC 8174 when they appear in capitals. Everything else, including
examples and notes, is informative.

The identifiers in the files begin with `vibe-` because they predate this
standard. They are permanent and do not tie an implementation to Vibe.

Anyone can implement MVC. This specification, the [JSON Schemas](schema) and
the [conformance files](conformance) are covered by the [MIT License](LICENSE).

## 1. Model

| Term | Meaning | Git analogue |
| --- | --- | --- |
| Checkpoint | An immutable snapshot of a song, with its author, summary, time and parents | commit |
| Version | A named pointer that moves forward as checkpoints are added | branch |
| Tag | A named pointer that stays where it is | tag |
| HEAD | The version currently being edited | HEAD |
| Combine | Record a checkpoint that has two parents | merge |
| Request | A proposal to combine one version into another, with its discussion | pull request |

Checkpoints form a directed acyclic graph. The **first parent** is the state
that was edited. A second parent is the history that was combined into it. A
checkpoint's own change is always measured against its first parent, and a
checkpoint without parents is measured against an empty song.

MVC does not standardize *how* two versions are combined. It standardizes
stable identities, so that any algorithm can match the same track or clip on
both sides, and it records the result.

## 2. Conformance

An implementation claims one or more of these roles.

| Role | Requirements |
| --- | --- |
| Log reader | Section 8, for reading |
| Log writer | Section 8, for writing |
| Store reader | Sections 3 to 6, for reading |
| Store writer | Store reader, plus everything addressed to writers in sections 3 to 7 |

Claims should name the draft, for example "MVC draft 1 log reader". Section 9
applies to every role.

JSON documents MUST be UTF-8 without a byte order mark and MUST satisfy the
matching file in [schema](schema). Objects MUST NOT repeat a member name. The
schemas describe shape. This text defines the rules a schema cannot express,
and takes precedence if the two disagree.

## 3. Store layout

A store is a folder. For a song saved as `Song.vibe` it is `Song.vibe-versions`
in the same folder.

```
Song.vibe-versions/
  FORMAT                     the ASCII text "vibe-versions 1"
  versions.json              names and what they point to
  .lock                      empty, see section 7
  objects/ab/cdef….json.zst  checkpoints and parts of songs
  audio/12/3456….bin         recordings
  mvc/                       optional, private to the mvc command
```

A **hash** is the SHA-256 digest of a file's *content*, written as 64 lowercase
hexadecimal digits. The first two digits name the folder and the other 62 begin
the filename.

- For `objects`, the content is the JSON text after decompression. The file is
  that text as one Zstandard frame without a dictionary. The compression level
  is free.
- For `audio`, the content is the original encoded file, byte for byte, including
  its container and metadata. Nothing is compressed or converted.

Readers MUST reject a FORMAT they do not support, after ignoring surrounding
whitespace. They MUST verify the hash of content before using it, and MUST
hash the bytes they read, not a re-encoded copy. They MUST ignore files they do
not recognize.

A folder without `versions.json` is an empty history whose HEAD is `Main`. If
`versions.json` exists, FORMAT MUST exist too.

Every reference in a store is a hash of content in the same store, so a store
can be copied, archived or synchronized as plain files, or committed to a Git
repository. Tools that translate line endings MUST be told to leave it alone. In
Git, `* -text` in a `.gitattributes` file does that. MVC checkpoints and Git
commits are separate histories, and one Git commit may add many checkpoints.

## 4. Canonical JSON

Equal parts of a song share one file only if every writer encodes them the same
way. Writers SHOULD use this encoding. Readers MUST accept any valid JSON.

1. No whitespace outside strings.
2. Object members sorted by name, comparing Unicode code points.
3. In strings, escape only `"` and `\`, and U+0000 to U+001F. Use `\b`, `\t`,
   `\n`, `\f` and `\r` where they apply, and `\u` with four lowercase
   hexadecimal digits otherwise. Write everything else as UTF-8.
4. Write integers as plain digits. Integer fields never have a decimal point.
5. Write other numbers with the fewest significant digits that read back as the
   same IEEE 754 double. Let the value be 0.*d* × 10^*k*, where *d* is those
   digits without trailing zeros.
   - If −5 < *k* ≤ 16, use positional notation, with at least one digit on each
     side of the point: `100.0`, `0.00001`, `-7.5`.
   - Otherwise put the point after the first digit, omit it if there is only one
     digit, and append `e`, the sign of the exponent and its digits without
     leading zeros: `1e-6`, `1.5e+16`.
   - Zero is `0.0`, or `-0.0` when negative.

NaN and infinities are not allowed. A writer that stores single-precision
values SHOULD choose the shortest digits that identify the *single*, so that
0.7 is written `0.7` and not `0.699999988079071`.

This differs from RFC 8785, which writes 100.0 as `100` and sorts by UTF-16 code
unit. [canonical.json](conformance/canonical.json) has test cases.

## 5. Checkpoints

A checkpoint is an object with these members and no `kind`.

| Member | Value |
| --- | --- |
| `parents` | Array of checkpoint hashes, first parent first. Empty for a root. |
| `root` | Hash of a project object |
| `author` | `{"kind":"musician"}`, or `{"kind":"producer"}` for an AI assistant |
| `summary` | One short line of plain text for people. It may be empty. |
| `time` | When it was recorded, as RFC 3339 in UTC ending in `Z`, with up to nine fractional digits |

A `producer` author has string members `thread` and `model`, and MAY have
`title` and `turn`. Either kind MAY have a `name`, for histories that several
people or assistants share. All are opaque and may be empty.

The optional member `request` marks an event of a request. Section 7.1
describes it.

Clocks disagree. Readers MUST use `parents`, never `time`, to decide ancestry.
They MAY use `time` to order unrelated checkpoints for display.

## 6. Songs

A song is a tree of objects, each stored under its own hash. Apart from
checkpoints, every object has a `kind`.

```
project ─┬─ track ─┬─ clip ── recording
         │         └─ lane
         ├─ cue
         └─ recording
```

Times and lengths are in **quarter notes** from the start of the song, or from
the start of the clip for notes and clip controls. Levels ending in `_db` are
decibels. Pan runs from −1 (left) to 1 (right). MIDI pitch 60 is middle C.
Colors are `[red, green, blue]` from 0 to 255. Optional members that a writer
omits have the default shown.

### 6.1 Identity

Tracks, clips, cues, lanes and inserts have an `id`: a random nonzero 64-bit
number written as 16 lowercase hexadecimal digits. An ID MUST be unique within a
song. Writers MUST keep it when the item is edited or moved and MUST choose a new
one when it is duplicated. Splitting a clip leaves the ID with the left part.

A hash identifies *content* and changes with every edit. An ID identifies the
*item* and never changes.

Notes and automation points have no ID. A note is matched by its pitch and start
within its clip, and several notes may share both. A point is matched by its
beat.

### 6.2 Project

| Member | Value |
| --- | --- |
| `kind` | `"project"` |
| `name`, `key` | Text, such as `"Tinsel Waltz"` and `"F minor"` |
| `bpm` | Opening tempo in quarter notes per minute |
| `meter` | Array of `{bar, start, numerator, denominator}`. `bar` counts from 1. Default 4/4. |
| `tempo` | Later tempo changes, `{beat, bpm, ramp}`. With `ramp`, the tempo glides from the previous value. Default none. |
| `keys` | Later key changes, `{beat, key}`. Default none. |
| `swing` | 0 to 1 |
| `repeat`, `loop_start`, `loop_end` | Loop playback switch and range |
| `master_db` | Master level |
| `tracks`, `cues` | Arrays of object hashes in display order |
| `samples` | Array of recording hashes, in order. It MUST include every recording the song uses. |

### 6.3 Track

| Member | Value |
| --- | --- |
| `kind`, `id` | `"track"` and its ID |
| `name`, `sound` | Text, and one of `keys`, `bass`, `pad`, `pluck`, `lead`, `bell`, `drums` or `audio` |
| `clips` | Array of clip hashes |
| `automation` | Array of lane hashes. Default none. |
| `volume_db`, `pan`, `mute`, `solo` | Mixer state |
| `cutoff` | Low-pass frequency in hertz |
| `drive`, `delay`, `space` | Effect amounts, 0 to 1 |
| `bus` | True for a bus that receives other tracks. Default false. |
| `routing` | `{output, sends, duck, amount, release}`. `output`, `duck` and the first item of each send are zero-based positions in the project's `tracks`, or null for the master or none. |
| `inserts` | Plug-ins in order, each with its own `id`. Default none. |

Only `audio` tracks hold clips with a `sample`.

### 6.4 Clip

| Member | Value |
| --- | --- |
| `kind`, `id`, `name` | `"clip"`, its ID and text |
| `start`, `length` | Position in the song and duration |
| `notes` | Rows of `[pitch, start, duration, velocity]`, with velocity from 0 to 1. An optional fifth item holds expression. |
| `order` | See below. Default is the row order. |
| `muted` | Default false |
| `sample` | Hash of a recording, or null. Default null. |
| `offset`, `fade_in`, `fade_out` | Seconds of the recording. Default 0. |
| `gain_db`, `semitones` | Default 0 |
| `reverse`, `repeat` | Play backwards, or loop to fill the clip. Default false. |

Writers MUST sort note rows by start and then pitch, keeping equal rows in their
original order. If that changes the order, `order[i]` is the original zero-based
position of row *i*, and `order` MUST be a permutation of all row positions.

A `sample` anywhere in a track or clip is a hash listed in the project's
`samples`. If the same recording is listed more than once, `sample_index` beside
it selects the position. Without it, the first match applies.

### 6.5 Lane

| Member | Value |
| --- | --- |
| `kind`, `id` | `"lane"` and its ID |
| `target` | What it controls: a name such as `"volume"` or `"pan"`, or an object for targets that need more detail |
| `bypass` | Default false |
| `points` | Array of `{beat, value, curve}` with strictly increasing `beat`. `curve` is `linear`, `hold`, `ease_in`, `ease_out` or `smooth`. Default `linear`. |

### 6.6 Cue

A cue is a section marker or a lyric line: `kind` (`"cue"`), `id`, `start`,
`text` and `lyric`, which is true for a sung line. Optional members are
`length`, `singer` and `words`, whose items have `text`, `start` relative to the
cue, and `duration`.

### 6.7 Other members

Studios keep more than this draft describes, such as effect settings, sampled
instruments and time-stretching. Readers MUST NOT reject an object because it
has members they do not know. A reader that cannot reproduce part of a song
SHOULD say so.

## 7. Names and writing

`versions.json` is one flat object, at most 1 MiB.

| Member name | Value | Meaning |
| --- | --- | --- |
| `HEAD` | Version name | The version being edited. It MUST exist in the same file. |
| `NAME` | Checkpoint hash | A version |
| `tag/NAME` | Checkpoint hash | A tag |
| `deleted/UNIX/NONCE/NAME` | Checkpoint hash | A version deleted at that Unix time, in seconds. NONCE is 16 random hexadecimal digits. |

```json
{"HEAD":"Main","Main":"2f6c…","Brighter hook":"9ad0…","tag/First mix":"51be…"}
```

NAME is 1 to 128 bytes of UTF-8 without `/`, `~`, control characters, or
whitespace at either end. It MUST NOT be `HEAD`. Names are compared exactly. A
version and a tag SHOULD NOT share a name. `Main` is the conventional first
version and SHOULD NOT be deleted or renamed.

Every other member name that contains `/` is reserved. Its value is a checkpoint
hash. Readers MUST NOT show it as a version, and writers MUST keep it unless
they know what it means. These are in use:

| Member name | Meaning |
| --- | --- |
| `request/N` | The latest event of request N, counted from 1. See section 7.1. |
| `stash/N` | Changes put aside. The song is the checkpoint's `root`, and its first parent is the checkpoint they were made on. |
| `remote/REMOTE/NAME` | Where a version was in another store when it was last read |
| `undo/UNIX/NONCE/NAME` | A checkpoint that a version moved away from at that Unix time. Writers MAY remove it after 30 days. |

**Adding a checkpoint.** Writers MUST:

1. Take an exclusive lock on `.lock` using the platform's whole-file lock
   (`flock` on Unix, `LockFileEx` on Windows), creating the file if needed.
2. Read `versions.json` after acquiring the lock.
3. Write missing objects and recordings. Write each to a temporary file, flush
   it to disk and rename it into place.
4. Replace `versions.json` the same way, with all other members unchanged.

An interrupted write then leaves unused files at worst, never a name that points
to something missing. Existing objects and recordings MUST NOT be modified.

A writer MAY do step 3 before step 1, so that others wait less. It MUST then
confirm under the lock that the version still points to the checkpoint its work
is based on, and that files it found instead of writing have not been collected.

**Deleting.** To delete a version, move its hash to a `deleted/` name. It can be
recovered for 30 days, after which writers MAY remove the name.

**Collecting.** Writers MAY remove objects and recordings that no name reaches,
while holding the lock. They MUST follow every member except `HEAD`, including
deleted and reserved names, through all parents, and SHOULD keep unreachable
files for 30 days.

### 7.1 Requests

A request asks to combine one version into another. Like a version it is a chain
of checkpoints, so its discussion is copied, merged into backups and checked for
damage together with the music. `request/N` names the newest one.

Each checkpoint in the chain records one event in its `request` member. The last
parent is the **head**, the checkpoint under review at that time. The first
parent is the previous event, which the first event does not have. `root` is the
head's `root`, `author` and `time` belong to the event, and `summary` is a short
description for software that does not know requests.

| `event` | Other members |
| --- | --- |
| `opened` | `from` and `into`, the two version names, and `title` and `body` |
| `edited` | Any of `title`, `body` and `into`, with their new values |
| `commented` | `body`. Optional `key` and `label` name the part of the song it is about. |
| `reviewed` | `verdict`, which is `approved` or `changes`, and `body` |
| `closed`, `reopened` | None |
| `merged` | `onto` and `result`, the target's checkpoints before and after |

An open request follows its version: if `from` has a newer checkpoint than the
head, that is what would be combined. A review counts for the head it was made
on, and a reviewer's latest review of that head replaces their earlier ones.
Readers MUST ignore events they do not know. Text is Markdown, and all of it is
untrusted.

A `key` is a path made of member names and IDs, such as
`/tracks/0000000000000001/clips/0000000000000012`. In it, `~1` stands for `/` and
`~0` for `~`.

## 8. Log

A log describes a history without containing the song. It is a single JSON object
that can be read without access to the store.

| Member | Value |
| --- | --- |
| `format` | `"vibe-version-log"` |
| `version` | `1`. It is independent of the store version. |
| `current` | The name HEAD refers to |
| `branches`, `tags` | Objects that map names to checkpoint IDs |
| `checkpoints` | Every checkpoint that a branch or tag reaches, exactly once, in any order |

Each checkpoint has:

| Member | Value |
| --- | --- |
| `id` | The checkpoint's hash. Readers MUST treat it as opaque, because the log lacks the data to recompute it. |
| `parents` | IDs, first parent first. Each MUST be in the log. |
| `time` | As in section 5 |
| `author` | `"musician"` or `"producer"` |
| `song_keys` | Names of project members that differ from the first parent |
| `tracks` | Tracks that differ from the first parent, each at most once |

Each item in `tracks` has the track's `id`, an `op` of `added`, `removed` or
`modified`, and `keys`. For `modified`, `keys` names the track members that
differ. Otherwise it is empty.

To derive the changes, compare members of the project and track *objects*,
treating an absent member as different from any value. In the project, first
replace each hash in `tracks` with that track's ID, so that `tracks` differs only
when tracks are added, removed or reordered. Editing a note therefore lists
`clips` for its track, because the clip's hash changed. Compare a root with an
empty object, so every member is listed, including `kind`.

`current` MUST be in `branches` unless the log has no checkpoints. The parent
links MUST NOT form a cycle. Writers MUST leave out `deleted/` and reserved
names, and checkpoints that only they reach. They SHOULD write names and `keys`
in code point order.

Readers MUST reject an unsupported `format` or `version`, repeated IDs, missing
parents and cycles. They MUST accept member names they do not know in
`song_keys` and `keys`.

A difference means the stored value changed. It does not promise an audible
difference.

## 9. Security and privacy

Treat a store or log from someone else as untrusted input.

- Names, summaries and titles are plain text. Escape them for the place they are
  shown, and never use them as paths or commands.
- Check that a hash is 64 lowercase hexadecimal digits before building a path
  from it.
- Limit decompressed size, graph size and nesting. Do not recurse along
  `parents`. Readers SHOULD accept objects of at least 16 MiB.
- Plug-in data in a song MUST NOT cause code to be loaded without the user's
  consent.

A store holds complete songs, including deleted recordings, along with names,
summaries and assistant thread titles. Tell people that before they share it. A
log leaves out songs, recordings, summaries and thread details, but its version
and tag names, times and IDs can still reveal or correlate activity.

Hashes detect damage. They do not show who wrote something. MVC has no
signatures.

## 10. Compatibility and extensions

**Stable identifiers.** `vibe-versions 1` and `vibe-version-log` version 1 will
always mean formats that a draft 1 reader can read. A change that would make such
a reader fail or misread a song needs a new version number.

**Additions.** Later drafts may add optional members to the same version. A
draft 1 reader that ignores them MUST still get a correct, if less complete,
result.

**Vendor members.** Anyone MAY add members named `x-VENDOR-NAME`, in lowercase, to
checkpoints, to project, track, clip, lane and cue objects, and to a log and its
checkpoints. Names without `x-` are reserved for this specification. A vendor
member:

- MUST NOT change the meaning of a standard member.
- MUST contain its data inline. A hash in a vendor member does not protect that
  object from collection.
- MUST NOT contain a member named `sample` at any depth, because readers resolve
  that name throughout a track.

Do not add members inside notes, plug-ins or other nested values. Existing
readers may reject them there.

**Preservation.** Old checkpoints are immutable, so unknown members in them
survive. A writer that loads a song and records a new checkpoint SHOULD carry
unknown members forward but MAY drop them. Do not rely on a vendor member to keep
anything the musician would miss.

## 11. Using the conformance suite

| File | Test |
| --- | --- |
| `canonical.json` | Parse `input`, encode it, and compare the text with `canonical`. |
| `songs.json` | Import the `.vibe` song in `file` and compare the hash of its project object with `root`. This tests Vibe's file format, which is outside this specification, so it is only for software that opens `.vibe` files. |
| `logs.json` | Accept `log` if and only if `valid` is true. |
| `demo.vibe-versions` | Read the store and restore each checkpoint. |
| `demo.log.json` | Derive a log from the demo store and compare it as JSON, ignoring the order of `checkpoints`. |

Store writers should also run `mvc check` on their own output. `cargo test` runs
the whole suite against the `mvc` command, including a set of damaged stores.

The demo store has two versions, a tag, a deleted version, a reserved name, a
combine, a recording, notes with a stored order, automation, lyrics and a vendor
member.

## 12. Implementations

| Implementation | Roles |
| --- | --- |
| [Vibe](https://github.com/cristonj/Vibe-DAW) | Store reader and writer, log writer |
| [mvc](src), the command and library in this repository | Every role |

Vibe drops vendor members when it records a new checkpoint, and refuses songs
beyond its own size limits. Its merge rules are in its [version notes](https://github.com/cristonj/Vibe-DAW/blob/main/docs/versions.md).
