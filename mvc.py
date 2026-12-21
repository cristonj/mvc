#!/usr/bin/env python3
"""Check, read and convert Music Version Control (MVC) song histories."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
from tempfile import TemporaryDirectory

from jsonschema import Draft202012Validator
from referencing import Registry, Resource

ROOT = Path(__file__).resolve().parent
FORMAT = "vibe-versions 1"
LIMIT = 256 * 1024 * 1024
HASH = re.compile(r"[0-9a-f]{64}")
LINKS = ("tracks", "cues", "clips", "automation")


class Invalid(Exception):
    """The input does not conform."""


def need(condition, message):
    if not condition:
        raise Invalid(message)


# JSON


def members(pairs):
    found = {}
    for name, value in pairs:
        need(name not in found, f"Repeated member {name!r}")
        found[name] = value
    return found


def constant(name):
    raise Invalid(f"{name} is not JSON")


def parse(data):
    try:
        text = data.decode("utf-8") if isinstance(data, bytes) else data
        return json.loads(text, object_pairs_hook=members, parse_constant=constant)
    except (UnicodeDecodeError, json.JSONDecodeError, RecursionError) as error:
        raise Invalid(f"Unreadable JSON: {error}") from error


def number(value):
    """Shortest round-trip digits in the notation of section 4."""
    sign, digits, exponent = re.fullmatch(
        r"(-?)([\d.]+)(?:e([+-]\d+))?", repr(value)
    ).groups()
    whole, _, part = digits.partition(".")
    digits = (whole + part).lstrip("0")
    k = len(whole) + int(exponent or 0) - (len(whole + part) - len(digits))
    digits = digits.rstrip("0")
    if not digits:
        return sign + "0.0"
    if 0 < k <= 16:
        return sign + digits[:k].ljust(k, "0") + "." + (digits[k:] or "0")
    if -5 < k <= 0:
        return sign + "0." + "0" * -k + digits
    return sign + digits[0] + ("." + digits[1:] if digits[1:] else "") + f"e{k - 1:+}"


def canonical(value):
    if isinstance(value, dict):
        rows = (f"{canonical(k)}:{canonical(value[k])}" for k in sorted(value))
        return "{" + ",".join(rows) + "}"
    if isinstance(value, list):
        return "[" + ",".join(map(canonical, value)) + "]"
    if isinstance(value, float):
        return number(value)
    return json.dumps(value, ensure_ascii=False)


def validators():
    schemas = {
        path.name: json.loads(path.read_text("utf-8"))
        for path in (ROOT / "schema").glob("*.json")
    }
    registry = Registry().with_resources(
        (name, Resource.from_contents(schema)) for name, schema in schemas.items()
    )
    return {
        name.split(".")[0]: Draft202012Validator({"$ref": name}, registry=registry)
        for name in schemas
    }


SCHEMAS = validators()


def shape(name, value, where):
    error = next(SCHEMAS[name].iter_errors(value), None)
    if error:
        while error.context:
            error = max(error.context, key=lambda e: len(e.absolute_path))
        path = "/".join(map(str, error.absolute_path))
        detail = error.message if len(error.message) <= 200 else error.message[-200:]
        raise Invalid(f"{where}: {path or 'document'}: {detail}")


def name_length(names):
    for name in names:
        need(len(name.encode()) <= 128, f"Name too long: {name!r}")


# Logs


def check_log(log):
    """Validate a parsed log and return its counts."""
    shape("log", log, "Log")
    nodes = {}
    for row in log["checkpoints"]:
        need(row["id"] not in nodes, f"Repeated checkpoint {row['id']}")
        nodes[row["id"]] = row
        changed = [track["id"] for track in row["tracks"]]
        need(len(set(changed)) == len(changed), f"Repeated track in {row['id']}")
    name_length([*log["branches"], *log["tags"]])
    tips = [*log["branches"].values(), *log["tags"].values()]
    need(not nodes or log["current"] in log["branches"], "current is not a branch")

    reached, queue = set(), tips
    while queue:
        item = queue.pop()
        need(item in nodes, f"Missing checkpoint {item}")
        if item not in reached:
            reached.add(item)
            queue.extend(nodes[item]["parents"])
    need(len(reached) == len(nodes), "A checkpoint is not reachable from any name")

    # Remove childless checkpoints until none remain. A cycle leaves some behind.
    children = Counter(p for row in nodes.values() for p in set(row["parents"]))
    ready = [item for item in nodes if not children[item]]
    for item in ready:
        for parent in set(nodes[item]["parents"]):
            children[parent] -= 1
            if not children[parent]:
                ready.append(parent)
    need(len(ready) == len(nodes), "Checkpoints form a cycle")
    return {
        "kind": "log",
        "checkpoints": len(nodes),
        "versions": len(log["branches"]),
        "tags": len(log["tags"]),
    }


# Stores


def zstd():
    try:
        from compression import zstd as module
    except ImportError:
        try:
            import zstandard as module
        except ImportError:
            sys.exit("Reading a store needs Python 3.14 or `pip install zstandard`")
    return module


class Store:
    """Read a store folder. Nothing here writes to it."""

    def __init__(self, folder):
        self.folder = Path(folder)
        self.zstd = zstd()
        self.objects = {}
        self.audio = set()
        self.loose = 0
        names = self.folder / "versions.json"
        stamp = self.folder / "FORMAT"
        if stamp.is_file():
            found = stamp.read_bytes()[:128].decode("ascii", "replace").strip()
            need(found == FORMAT, f"Unsupported format {found!r}")
        else:
            need(not names.is_file(), "Missing FORMAT")
        self.refs = {"HEAD": "Main"}
        if names.is_file():
            data = names.read_bytes()
            need(len(data) <= 1024 * 1024, "versions.json is larger than 1 MiB")
            self.refs = parse(data)
            shape("versions", self.refs, "versions.json")
            need(self.refs["HEAD"] in self.refs, "HEAD names a missing version")
            name_length(k for k in self.refs if "/" not in k)

    def read(self, digest, audio=False):
        need(isinstance(digest, str) and HASH.fullmatch(digest), f"Invalid hash {digest!r}")
        kind, suffix = ("audio", ".bin") if audio else ("objects", ".json.zst")
        path = self.folder / kind / digest[:2] / (digest[2:] + suffix)
        try:
            with path.open("rb") if audio else self.zstd.open(path, "rb") as stream:
                data = stream.read(LIMIT + 1)
        except (OSError, EOFError, self.zstd.ZstdError) as error:
            raise Invalid(f"Unreadable {kind} {digest}: {error}") from error
        need(len(data) <= LIMIT, f"Oversized {kind} {digest}")
        need(hashlib.sha256(data).hexdigest() == digest, f"Damaged {kind} {digest}")
        return data

    def get(self, digest, kind=None):
        """Read an object once, checking its shape and kind."""
        if digest not in self.objects:
            data = self.read(digest)
            value = parse(data)
            shape("objects", value, digest)
            self.loose += canonical(value).encode() != data
            self.objects[digest] = value
        value = self.objects[digest]
        need(value.get("kind") == kind, f"{digest} is not a {kind or 'checkpoint'}")
        return value

    def walk(self, tips):
        """Every checkpoint reachable from the given hashes, by hash."""
        found, queue = {}, list(tips)
        while queue:
            digest = queue.pop()
            if digest not in found:
                found[digest] = self.get(digest)
                queue.extend(found[digest]["parents"])
        return found

    def check_song(self, root):
        project = self.get(root, "project")
        samples = project["samples"]
        for digest in samples:
            if digest not in self.audio:
                self.read(digest, audio=True)
                self.audio.add(digest)
        ids = [self.get(digest, "cue")["id"] for digest in project["cues"]]
        for digest in project["tracks"]:
            track = self.get(digest, "track")
            ids.append(track["id"])
            ids += [slot["id"] for slot in track.get("inserts", [])]
            self.check_samples(track, samples)
            routing = track.get("routing", {})
            targets = [routing.get("output"), routing.get("duck")]
            targets += [send[0] for send in routing.get("sends", [])]
            need(
                all(i is None or i < len(project["tracks"]) for i in targets),
                f"Routing to a missing track in {digest}",
            )
            for item in track["clips"]:
                clip = self.get(item, "clip")
                ids.append(clip["id"])
                self.check_samples(clip, samples)
                need(
                    clip.get("sample") is None or track["sound"] == "audio",
                    f"Recording on an instrument track in {item}",
                )
                notes = [(row[1], row[0]) for row in clip["notes"]]
                need(notes == sorted(notes), f"Unsorted notes in {item}")
                order = clip.get("order", range(len(notes)))
                need(sorted(order) == [*range(len(notes))], f"Invalid note order in {item}")
            for item in track.get("automation", []):
                lane = self.get(item, "lane")
                ids.append(lane["id"])
                beats = [point["beat"] for point in lane["points"]]
                need(beats == sorted(set(beats)), f"Unsorted points in {item}")
        need(len(set(ids)) == len(ids), f"Repeated ID in song {root}")

    def check_samples(self, value, samples):
        queue = [value]
        while queue:
            item = queue.pop()
            if isinstance(item, dict):
                used = item.get("sample")
                if used is not None:
                    need(used in samples, f"Unlisted recording {used}")
                    index = item.get("sample_index", samples.index(used))
                    need(
                        index < len(samples) and samples[index] == used,
                        "sample_index selects another recording",
                    )
                queue.extend(item.values())
            elif isinstance(item, list):
                queue.extend(item)

    def check(self):
        checkpoints = self.walk(v for k, v in self.refs.items() if k != "HEAD")
        for root in {c["root"] for c in checkpoints.values()}:
            self.check_song(root)
        return {
            "kind": "store",
            "checkpoints": len(checkpoints),
            "versions": len(self.names()),
            "tags": len(self.names("tag/")),
            "objects": len(self.objects),
            "recordings": len(self.audio),
            "noncanonical_objects": self.loose,
        }

    def names(self, prefix=""):
        """Versions, or tags with the prefix `tag/`, and the checkpoints they name."""
        found = {k[len(prefix):]: v for k, v in self.refs.items() if k.startswith(prefix)}
        return {k: v for k, v in sorted(found.items()) if "/" not in k and k != "HEAD"}

    def resolve(self, name="HEAD"):
        """The hash for HEAD, a version, a tag, a hash or a unique hash prefix."""
        name = self.refs["HEAD"] if name == "HEAD" else name
        found = self.names().get(name) or self.names("tag/").get(name)
        if found:
            return found
        known = self.walk(v for k, v in self.refs.items() if k != "HEAD")
        matches = [digest for digest in known if len(name) >= 4 and digest.startswith(name)]
        need(matches, f"No version, tag or checkpoint {name!r}")
        need(len(matches) == 1, f"{name!r} matches more than one checkpoint")
        return matches[0]

    def show(self, name="HEAD"):
        """One checkpoint as plain data, with its whole song nested under `song`."""
        digest = self.resolve(name)
        checkpoint = dict(self.get(digest))
        song = dict(self.get(checkpoint.pop("root"), "project"))
        song["cues"] = [self.get(item, "cue") for item in song["cues"]]
        song["tracks"] = [dict(self.get(item, "track")) for item in song["tracks"]]
        for track in song["tracks"]:
            track["clips"] = [self.get(item, "clip") for item in track["clips"]]
            track["automation"] = [self.get(item, "lane") for item in track.get("automation", [])]
        return {"id": digest, **checkpoint, "song": song}

    def snapshot(self, root):
        song = dict(self.get(root, "project"))
        tracks = {}
        for digest in song["tracks"]:
            track = self.get(digest, "track")
            tracks[track["id"]] = track
        song["tracks"] = list(tracks)
        return song, tracks

    def log(self):
        """Derive a log as described in section 8."""

        def differ(a, b):
            names = sorted(a.keys() | b.keys())
            return [
                k for k in names if k not in a or k not in b or canonical(a[k]) != canonical(b[k])
            ]

        branches, tags = self.names(), self.names("tag/")
        found = self.walk([*branches.values(), *tags.values()])
        rows = []
        for digest, node in sorted(found.items(), key=lambda x: (x[1]["time"], x[0]), reverse=True):
            before = {}, {}
            if node["parents"]:
                before = self.snapshot(found[node["parents"][0]]["root"])
            after = self.snapshot(node["root"])
            changes = []
            for item in sorted(before[1].keys() | after[1].keys()):
                old, new = before[1].get(item), after[1].get(item)
                op = "added" if old is None else "removed" if new is None else "modified"
                keys = differ(old, new) if op == "modified" else []
                if keys or op != "modified":
                    changes.append({"id": item, "op": op, "keys": keys})
            rows.append(
                {
                    "id": digest,
                    "parents": node["parents"],
                    "time": node["time"],
                    "author": node["author"]["kind"],
                    "song_keys": differ(before[0], after[0]),
                    "tracks": changes,
                }
            )
        return {
            "format": "vibe-version-log",
            "version": 1,
            "current": self.refs["HEAD"],
            "branches": branches,
            "tags": tags,
            "checkpoints": rows,
        }


# Conformance suite


def damage(folder):
    """Named ways to break the demo store. A reader must reject each result."""
    names = folder / "versions.json"
    refs = json.loads(names.read_text("utf-8"))
    main = refs[refs["HEAD"]]

    def write(**changes):
        names.write_text(json.dumps(refs | changes), "utf-8")

    def replace():
        path = folder / "objects" / main[:2] / f"{main[2:]}.json.zst"
        path.write_bytes(zstd().compress(b"{}"))

    return {
        "missing FORMAT": lambda: (folder / "FORMAT").unlink(),
        "newer FORMAT": lambda: (folder / "FORMAT").write_text("vibe-versions 2"),
        "HEAD without a version": lambda: write(HEAD="Gone"),
        "invalid version name": lambda: write(**{"a~b": main}),
        "reference that is not a hash": lambda: write(Main=main.upper()),
        "reference to a missing checkpoint": lambda: write(Main="0" * 64),
        "replaced object": replace,
        "missing recording": lambda: shutil.rmtree(folder / "audio"),
    }


def rejects(action):
    try:
        action()
    except Invalid:
        return True
    return False


def run_suite():
    suite = ROOT / "conformance"
    need(suite.is_dir(), "The conformance suite needs a checkout of the MVC repository")
    demo = suite / "demo.vibe-versions"
    failed = []

    def expect(passed, name):
        print(("ok    " if passed else "FAIL  ") + name)
        if not passed:
            failed.append(name)

    for schema in (ROOT / "schema").glob("*.json"):
        Draft202012Validator.check_schema(json.loads(schema.read_text("utf-8")))
    for case in parse((suite / "canonical.json").read_bytes()):
        passed = canonical(parse(case["input"])) == case["canonical"]
        expect(passed, f"canonical: {case['name']}")
    for case in parse((suite / "logs.json").read_bytes()):
        passed = rejects(lambda: check_log(case["log"])) != case["valid"]
        expect(passed, f"log: {case['name']}")

    store = Store(demo)
    expect(not rejects(store.check) and not store.loose, "store: demo")
    log = store.log()
    expect(not rejects(lambda: check_log(log)), "log: derived from the demo store")
    text = [*history(demo)]
    expect(len(text) == 5 and "Removed Tape  (Main)" in text[0], "store: history for people")
    song = store.show("First mix")["song"]
    expect([t["name"] for t in song["tracks"]] == ["Velvet keys", "Tape"], "store: show a tag")
    expect(log == parse((suite / "demo.log.json").read_bytes()), "log: matches demo.log.json")
    with TemporaryDirectory() as temp:
        for i, name in enumerate(damage(demo)):
            copy = Path(temp) / str(i)
            shutil.copytree(demo, copy)
            damage(copy)[name]()
            expect(rejects(lambda: Store(copy).check()), f"damaged store: {name}")

        sys.path.insert(0, str(ROOT / "examples"))
        from write_store import write_demo

        write_demo(Path(temp) / "written")
        written = Store(Path(temp) / "written")
        expect(written.refs == store.refs, "example: writes the same store")
    if failed:
        raise Invalid(f"{len(failed)} cases failed")


def check(path):
    """Validate a store folder or a log file. Raises Invalid."""
    path = Path(path)
    need(path.exists(), f"{path} does not exist")
    return Store(path).check() if path.is_dir() else check_log(parse(path.read_bytes()))


def history(path):
    """Lines describing a store or log for people, newest first."""
    check(path)
    store = Store(path) if Path(path).is_dir() else None
    log = store.log() if store else parse(Path(path).read_bytes())
    for node in sorted(log["checkpoints"], key=lambda n: (n["time"], n["id"]), reverse=True):
        if store:
            text = " ".join(store.get(node["id"])["summary"].split())
        else:
            # A log has no summaries, so describe the changes it lists.
            tracks = Counter(track["op"] for track in node["tracks"])
            fields = [key for key in node["song_keys"] if key != "tracks"]
            text = ", ".join(
                [f"{n} track{'s' * (n > 1)} {op}" for op, n in tracks.items()]
                + (["song settings"] if len(fields) > 3 else fields)
            )
        text = "".join(c if c.isprintable() else "?" for c in text or "No changes")
        names = [n for n, tip in log["branches"].items() if tip == node["id"]]
        names += [f"tag: {n}" for n, tip in log["tags"].items() if tip == node["id"]]
        label = f"  ({', '.join(names)})" if names else ""
        when = node["time"][:16].replace("T", " ")
        yield f"{node['id'][:8]}  {when}  {node['author']:8}  {text}{label}"


def main():
    parser = argparse.ArgumentParser(prog="mvc", description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("check", help="validate a store folder or a log file")
    command.add_argument("path", type=Path)
    command.add_argument("--json", action="store_true", help="print the result as JSON")
    command = commands.add_parser("history", help="list the checkpoints of a store or log")
    command.add_argument("path", type=Path)
    command = commands.add_parser("log", help="print the log of a store")
    command.add_argument("path", type=Path)
    command = commands.add_parser("show", help="print one checkpoint and its song as JSON")
    command.add_argument("path", type=Path)
    command.add_argument("name", nargs="?", default="HEAD", help="version, tag or hash")
    commands.add_parser("test", help="run the conformance suite")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    as_json = args.command == "check" and args.json
    try:
        if args.command == "test":
            run_suite()
        elif args.command == "check":
            report = check(args.path)
            if as_json:
                print(json.dumps({"valid": True, **report}))
            else:
                kind = report.pop("kind")
                counts = (f"{n} {name if n > 1 else name[:-1]}" for name, n in report.items() if n)
                print(f"valid {kind}:", ", ".join(counts) or "empty")
        elif args.command == "history":
            for text in history(args.path):
                print(text)
        else:
            need(args.path.is_dir(), f"{args.path} is not a store folder")
            store = Store(args.path)
            value = store.log() if args.command == "log" else store.show(args.name)
            print(json.dumps(value, ensure_ascii=False, indent=2))
    except Invalid as error:
        if as_json:
            print(json.dumps({"valid": False, "error": str(error)}))
            sys.exit(1)
        sys.exit(f"invalid: {error}")


if __name__ == "__main__":
    main()
