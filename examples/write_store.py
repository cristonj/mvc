#!/usr/bin/env python3
"""Write a complete MVC store. The result is the demo store in conformance/."""
import hashlib
import json
import math
from pathlib import Path
import struct
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from mvc import canonical, zstd


class Writer:
    """Write a new store. Changing a shared store also needs the lock in section 7."""

    def __init__(self, folder):
        self.folder = Path(folder)
        self.folder.mkdir(parents=True)
        (self.folder / "FORMAT").write_bytes(b"vibe-versions 1")

    def put(self, folder, data, content, suffix):
        digest = hashlib.sha256(content).hexdigest()
        path = self.folder / folder / digest[:2] / (digest[2:] + suffix)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return digest

    def object(self, **members):
        content = canonical(members).encode()
        return self.put("objects", zstd().compress(content), content, ".json.zst")

    def audio(self, data):
        return self.put("audio", data, data, ".bin")

    def checkpoint(self, root, summary, minute, *parents, author=None):
        return self.object(
            parents=list(parents),
            root=root,
            author=author or {"kind": "musician"},
            summary=summary,
            time=f"2026-12-21T20:{minute:02}:00Z",
        )

    def names(self, **refs):
        # Objects first, names last, so a name never points to something missing.
        path = self.folder / "versions.json"
        path.write_text(json.dumps(refs, ensure_ascii=False, indent=2) + "\n", "utf-8", newline="\n")


def tone(rate=8000, frames=800):
    """A tenth of a second of A3 as a 16-bit mono WAV file."""
    wave = (round(9000 * math.sin(math.tau * 220 * i / rate)) for i in range(frames))
    data = struct.pack(f"<{frames}h", *wave)
    header = struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF", 36 + len(data), b"WAVE", b"fmt ", 16, 1, 1, rate, rate * 2, 2, 16,
        b"data", len(data),
    )
    return header + data


def write_demo(folder):
    out = Writer(folder)

    def clip(item, name, start, length, notes=(), **more):
        # Notes are stored by start and pitch. `order` restores the player's order.
        order = sorted(range(len(notes)), key=lambda i: (notes[i][1], notes[i][0]))
        if order != sorted(order):
            more["order"] = order
        settings = {
            "muted": False, "sample": None, "offset": 0.0, "reverse": False, "repeat": False,
            "gain_db": 0.0, "semitones": 0.0, "fade_in": 0.0, "fade_out": 0.0,
        }
        return out.object(
            kind="clip", id=item, name=name, start=start, length=length,
            notes=[list(notes[i]) for i in order], **(settings | more),
        )

    def track(item, name, sound, clips, **more):
        settings = {
            "volume_db": -6.0, "pan": 0.0, "mute": False, "solo": False, "bus": False,
            "cutoff": 20000.0, "drive": 0.0, "delay": 0.0, "space": 0.2,
            "routing": {
                "output": None, "duck": None, "amount": 0.7, "release": 0.18,
                "sends": [[None, 0.25], [None, 0.25]],
            },
        }
        return out.object(
            kind="track", id=item, name=name, sound=sound, clips=clips, **(settings | more)
        )

    def song(tracks, bpm=96.0, **more):
        return out.object(
            kind="project", name="Tinsel Waltz", key="F major", bpm=bpm, swing=0.0,
            repeat=False, loop_start=0.0, loop_end=12.0, master_db=0.0,
            meter=[{"bar": 1, "start": 0.0, "numerator": 3, "denominator": 4}],
            tracks=tracks, cues=[lyric], samples=[recording], **more,
        )

    recording = out.audio(tone())
    lyric = out.object(
        kind="cue", id="00000000000000c1", start=0.0, text="Snow on the wire", lyric=True
    )
    fade = out.object(
        kind="lane", id="00000000000000a1", target="volume", bypass=False,
        points=[{"beat": 0.0, "value": -12.0}, {"beat": 6.0, "value": -6.0, "curve": "smooth"}],
    )
    chord = [(72, 0.0, 3.0, 0.7), (65, 0.0, 3.0, 0.8), (69, 0.0, 3.0, 0.75)]
    melody = [(77, 3.0, 1.5, 0.9), (76, 4.5, 0.5, 0.7), (74, 5.0, 1.0, 0.8)]

    chords = clip("0000000000000011", "Chords", 0.0, 6.0, chord)
    keys = track("0000000000000001", "Velvet keys", "keys", [chords], automation=[fade])
    hit = clip("0000000000000021", "Bell", 0.0, 1.0, sample=recording)
    tape = track("0000000000000002", "Tape", "audio", [hit])
    start = out.checkpoint(song([keys, tape]), "Starting point", 0)

    # One version adds a melody while the other changes the tempo.
    hook = clip("0000000000000012", "Hook", 6.0, 6.0, melody)
    bright = track("0000000000000001", "Velvet keys", "keys", [chords, hook], automation=[fade])
    producer = {"kind": "producer", "thread": "", "model": "", "title": "Chorus"}
    forked = out.checkpoint(
        song([bright, tape]), "Added a melody", 5, start, author=producer
    )
    faster = out.checkpoint(song([keys, tape], bpm=104.0), "Raised the tempo to 104", 7, start)
    combined = out.checkpoint(
        song([bright, tape], bpm=104.0), "Combined Brighter hook", 9, faster, forked
    )

    # A vendor member, an unused idea that was deleted, and a reserved name.
    marked = out.checkpoint(
        song([bright], bpm=104.0, **{"x-example-mood": "wintry"}), "Removed Tape", 12, combined
    )
    slow = out.checkpoint(song([keys, tape], bpm=60.0), "Tried half speed", 14, start)
    out.names(**{
        "HEAD": "Main",
        "Brighter hook": forked,
        "Main": marked,
        "deleted/1797883200/5d3f0a917c2be468/Half speed": slow,
        "future/Pinned": start,
        "tag/First mix": start,
    })


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: write_store.py NEW_FOLDER")
    write_demo(sys.argv[1])
