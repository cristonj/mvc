//! Standard MIDI File export, for software that does not read `.vibe` files.
use crate::json::{list, number, text};
use serde_json::Value;

const TICKS: f64 = 480.;

fn variable(mut value: u32, into: &mut Vec<u8>) {
    let mut bytes = vec![(value & 127) as u8];
    while value > 127 {
        value >>= 7;
        bytes.push((value & 127) as u8 | 128)
    }
    into.extend(bytes.iter().rev())
}

fn chunk(mut events: Vec<(u32, u8, Vec<u8>)>, into: &mut Vec<u8>) {
    events.sort_by_key(|(tick, rank, _)| (*tick, *rank));
    let mut body = vec![];
    let mut now = 0;
    for (tick, _, data) in events {
        variable(tick - now, &mut body);
        body.extend(data);
        now = tick
    }
    body.extend([0, 0xff, 0x2f, 0]);
    into.extend(b"MTrk");
    into.extend((body.len() as u32).to_be_bytes());
    into.extend(body)
}
fn meta(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut event = vec![0xff, kind];
    variable(data.len() as u32, &mut event);
    event.extend(data);
    event
}
fn tick(beat: f64) -> u32 {
    (beat.max(0.) * TICKS).round() as u32
}

/// The notes, tempo, time signatures, markers and lyrics of a nested song.
/// Recordings, effects and muted clips are left out.
pub fn export(song: &Value) -> Vec<u8> {
    let tracks: Vec<&Value> =
        list(song, "tracks").iter().filter(|t| list(t, "clips").iter().any(|c| !list(c, "notes").is_empty())).collect();
    let mut file = b"MThd\0\0\0\x06\0\x01".to_vec();
    file.extend((tracks.len() as u16 + 1).to_be_bytes());
    file.extend((TICKS as u16).to_be_bytes());

    let mut events = vec![(0, 0, meta(3, text(song, "name").as_bytes()))];
    let tempo = |bpm: f64| meta(0x51, &((60_000_000. / bpm.max(1.)).round() as u32).to_be_bytes()[1..]);
    events.push((0, 1, tempo(number(song, "bpm"))));
    for change in list(song, "tempo") {
        events.push((tick(number(change, "beat")), 1, tempo(number(change, "bpm"))))
    }
    for m in list(song, "meter") {
        let power = number(m, "denominator").max(1.).log2() as u8;
        events.push((tick(number(m, "start")), 1, meta(0x58, &[number(m, "numerator") as u8, power, 24, 8])))
    }
    for cue in list(song, "cues") {
        let kind = if cue["lyric"] == true { 5 } else { 6 };
        events.push((tick(number(cue, "start")), 2, meta(kind, text(cue, "text").as_bytes())))
    }
    chunk(events, &mut file);

    let mut next = 0u8;
    for track in tracks {
        let channel = if text(track, "sound") == "drums" {
            9
        } else {
            let channel = next;
            next = (next + 1) % 16;
            if next == 9 {
                next = 10
            }
            channel
        };
        let mut events = vec![(0, 0, meta(3, text(track, "name").as_bytes()))];
        for clip in list(track, "clips").iter().filter(|c| c["muted"] != true) {
            let (start, end) = (number(clip, "start"), number(clip, "start") + number(clip, "length"));
            for note in list(clip, "notes") {
                let field = |i: usize| note[i].as_f64().unwrap_or_default();
                let on = start + field(1);
                // Notes stop with their clip, and off comes before on.
                let off = tick((on + field(2)).min(end)).max(tick(on) + 1);
                let velocity = (field(3) * 127.).round().clamp(1., 127.) as u8;
                events.push((tick(on), 3, vec![0x90 | channel, field(0) as u8, velocity]));
                events.push((off, 1, vec![0x80 | channel, field(0) as u8, 0]));
            }
        }
        chunk(events, &mut file)
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_lengths() {
        for (value, bytes) in [(0, vec![0]), (127, vec![127]), (128, vec![0x81, 0]), (0x4000, vec![0x81, 0x80, 0])] {
            let mut out = vec![];
            variable(value, &mut out);
            assert_eq!(out, bytes)
        }
    }
}
