//! What the timestamps of a Matroska file say of the sound of its track:
//! where it begins, where some is missing or lies over other sound, and how
//! far the two run apart (docs/matroska.md).

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use oadec_engine::source::{MkvTrack, Source, arriving};
use serde_json::Value;

#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
use mkv::{AUDIO, Lacing, SIMPLE_BLOCK, el, simple, uint};

const MS: i64 = 1_000_000;

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
    std::fs::read(dir.join(name)).unwrap()
}

/// A file that is removed when the test is done with it.
struct Temp(PathBuf);

impl Temp {
    fn new(bytes: &[u8]) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static MADE: AtomicU32 = AtomicU32::new(0);
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        let name = format!("oadec-stamps-{}-{made}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A pipe that gives a few bytes at a time.
struct Dribble(io::Cursor<Vec<u8>>, usize);

impl Read for Dribble {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

/// A block of the track: its timestamp in milliseconds, and its frames.
type Timed<'a> = (i64, Vec<&'a [u8]>);

/// The start of an authored scene: half a second at 48 kHz.
fn scene() -> Vec<u8> {
    let stream = fixture("authored-scene.mlp");
    mkv::frames(&stream, true)[..600].concat()
}

/// The units of a 48 kHz stream, `laced` to a block, each block at its time:
/// 40 samples a unit, to the nearest millisecond.
fn on_time(stream: &[u8], laced: usize) -> Vec<Timed<'_>> {
    mkv::frames(stream, true)
        .chunks(laced)
        .enumerate()
        .map(|(k, frames)| {
            let samples = (k * laced * 40) as i64;
            ((samples * 1000 + 24_000) / 48_000, frames.to_vec())
        })
        .collect()
}

/// A file of `blocks`, a cluster to each, as track 2 with `extra` in its entry.
fn timed(blocks: &[Timed<'_>], codec: &str, extra: &[u8]) -> Vec<u8> {
    let clusters: Vec<Vec<u8>> = blocks
        .iter()
        .map(|(at, frames)| {
            let lacing = if frames.len() == 1 {
                Lacing::None
            } else {
                Lacing::Ebml
            };
            // a timestamp below 0 is one of the block alone
            let cluster = (*at).max(0);
            let block = simple(2, (at - cluster) as i16, lacing, frames);
            mkv::cluster(cluster as u64, &[block])
        })
        .collect();
    mkv::file(&[mkv::track(2, AUDIO, codec, extra)], &clusters)
}

/// The `timestamps` of a report on `file`, and the lines said of them: the
/// same by any size of read, through a pipe, and from two readers of which
/// now the one is ahead and now the other.
fn stamped(file: &[u8]) -> (Value, Vec<String>) {
    let told = |track: &MkvTrack| {
        assert!(!track.is_faulty());
        let of = track.to_json()["container"]["timestamps"].clone();
        (of, track.said())
    };
    let kept = Temp::new(file);
    let source = Source::named(&kept.0, None).unwrap();
    let (mut one, mut other) = (source.open().unwrap(), source.open().unwrap());
    let (mut few, mut more) = (vec![0; 700], vec![0; 1100]);
    while one.read(&mut few).unwrap() + other.read(&mut more).unwrap() > 0 {
        std::mem::swap(&mut few, &mut more);
    }
    let first = told(source.track().unwrap());
    for (most, len) in [(1013, 7), (1 << 20, 977), (5, 1 << 20)] {
        let pipe = Dribble(io::Cursor::new(file.to_vec()), most);
        let (mut reader, track) = arriving(pipe, "a pipe", None).unwrap();
        let mut buf = vec![0; len];
        while reader.read(&mut buf).unwrap() > 0 {}
        assert_eq!(told(&track.unwrap()), first, "{most} {len}");
    }
    first
}

/// Holds the fields of a report against what they are to be.
fn holds(of: &Value, fields: &[(&str, i64)]) {
    for &(name, value) in fields {
        assert_eq!(of[name], value, "{name} of {of:#}");
    }
}

#[test]
fn timestamps_that_say_what_the_sound_does_are_nothing_to_speak_of() {
    let stream = scene();
    for laced in [1, 7] {
        let blocks = on_time(&stream, laced);
        let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        assert!(said.is_empty(), "{laced}: {said:?}");
        assert_eq!(
            (&of["why_not"], &of["drifts"]),
            (&Value::Null, &false.into())
        );
        assert_eq!(of["basis"], "units");
        holds(
            &of,
            &[
                ("first_ns", 0),
                ("last_ns", blocks.last().unwrap().0 * MS),
                ("tick_ns", MS),
                ("sound_ns", 500 * MS),
                ("blocks", blocks.len() as i64),
                // only the first frame of a lace has a timestamp
                ("derived_frames", 600 - blocks.len() as i64),
                ("unmatched_blocks", 0),
                ("gaps", 0),
                ("overlaps", 0),
                ("stray_timestamps", 0),
            ],
        );
        assert_eq!(of["steps"].as_array().unwrap().len(), 0);
        assert!(of["drift_ns"].as_i64().unwrap().abs() <= MS);
    }
}

#[test]
fn a_track_that_begins_late_or_early_says_when() {
    let stream = scene();
    for (by, line) in [
        (83, Some("begins at 0.083 s of the file")),
        (-7, Some("begins at -0.007 s of the file")),
        (1, None),
    ] {
        let mut blocks = on_time(&stream, 6);
        blocks.iter_mut().for_each(|(at, _)| *at += by);
        let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        holds(&of, &[("first_ns", by * MS), ("gaps", 0), ("overlaps", 0)]);
        assert_eq!(said.len(), usize::from(line.is_some()), "{said:?}");
        assert!(line.is_none_or(|line| said[0].ends_with(line)), "{said:?}");
    }
}

/// A block that is gone leaves a gap of its length where it was.
#[test]
fn a_block_that_was_taken_out_is_a_gap() {
    let stream = scene();
    let mut blocks = on_time(&stream, 6);
    // 6 units are 5 ms, and every timestamp is exact
    let ahead = blocks[..40].iter().flat_map(|of| &of.1);
    let ahead: usize = ahead.map(|frame| frame.len()).sum();
    blocks.remove(40);
    let file = timed(&blocks, "A_TRUEHD", &[]);
    let (of, said) = stamped(&file);
    holds(&of, &[("gaps", 1), ("gaps_ns", 5 * MS), ("drift_ns", 0)]);
    assert_eq!(of["steps"].as_array().unwrap().len(), 1);
    let step = &of["steps"][0];
    holds(
        step,
        &[
            ("track_offset", ahead as i64),
            ("length_ns", 5 * MS),
            ("timestamp_ns", 205 * MS),
            ("sound_ns", 200 * MS),
        ],
    );
    let offset = step["offset"].as_u64().unwrap();
    assert_eq!(u32::from(file[offset as usize]), SIMPLE_BLOCK);
    assert_eq!(
        said,
        [format!(
            "timestamps: 1 gap in the sound, 0.005 s in all; the first before 0.205 s of the \
             file, at byte {offset}"
        )]
    );
    // where one block alone is behind it
    let mut blocks = on_time(&stream, 6);
    blocks.remove(98);
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(&of, &[("gaps", 1), ("gaps_ns", 5 * MS), ("drift_ns", 0)]);
}

/// Blocks from one on that begin before the one ahead of them has ended.
#[test]
fn blocks_that_lie_over_one_another_are_an_overlap() {
    let stream = scene();
    let mut blocks = on_time(&stream, 6);
    blocks[50..].iter_mut().for_each(|(at, _)| *at -= 12);
    blocks[80..].iter_mut().for_each(|(at, _)| *at -= 3);
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(
        &of,
        &[
            ("overlaps", 2),
            ("overlaps_ns", 15 * MS),
            ("gaps", 0),
            ("gaps_ns", 0),
            ("drift_ns", 0),
        ],
    );
    holds(
        &of["steps"][0],
        &[("length_ns", -12 * MS), ("sound_ns", 250 * MS)],
    );
    holds(&of["steps"][1], &[("length_ns", -3 * MS)]);
    assert_eq!(said.len(), 1);
    assert!(said[0].starts_with("timestamps: 2 overlaps in the sound, 0.015 s in all; "));
}

/// Each has a line of its own, with the first place of its kind.
#[test]
fn a_gap_and_an_overlap_are_told_each_at_its_place() {
    let stream = scene();
    let mut blocks = on_time(&stream, 6);
    blocks[30..].iter_mut().for_each(|(at, _)| *at += 20);
    blocks[60..].iter_mut().for_each(|(at, _)| *at -= 5);
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(&of, &[("gaps_ns", 20 * MS), ("overlaps_ns", 5 * MS)]);
    assert_eq!(said.len(), 2, "{said:?}");
    for (line, what, at) in [
        (&said[0], "1 gap in", "before 0.170 s"),
        (&said[1], "1 overlap in", "before 0.315 s"),
    ] {
        assert!(line.contains(what) && line.contains(at), "{line}");
    }
}

/// One timestamp that goes back is out of line alone, and moves no sound.
#[test]
fn a_single_timestamp_that_goes_back_is_no_overlap() {
    let stream = scene();
    let mut blocks = on_time(&stream, 6);
    blocks[30].0 -= 100;
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(
        &of,
        &[
            ("stray_timestamps", 1),
            ("overlaps", 0),
            ("gaps", 0),
            ("drift_ns", 0),
        ],
    );
    assert!(said.is_empty(), "{said:?}");
    // two that agree are where the sound lies
    blocks[31].0 -= 100;
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(
        &of,
        &[("stray_timestamps", 0), ("overlaps", 1), ("gaps", 1)],
    );
}

/// A step is more than a tick, and what is less is rounding.
#[test]
fn one_tick_is_rounding() {
    let stream = scene();
    for (by, gaps) in [(1, 0), (2, 1)] {
        let mut blocks = on_time(&stream, 6);
        blocks[30..].iter_mut().for_each(|(at, _)| *at += by);
        let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        holds(&of, &[("gaps", gaps)]);
    }
}

/// Timestamps of a clock that is 2 % off: no step from one to the next, and
/// 10 ms in half a second.
#[test]
fn a_clock_that_is_off_is_drift() {
    let stream = scene();
    for (percent, runs) in [(102, "longer"), (98, "shorter")] {
        let mut blocks = on_time(&stream, 6);
        blocks
            .iter_mut()
            .for_each(|(at, _)| *at = *at * percent / 100);
        let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        holds(&of, &[("gaps", 0), ("overlaps", 0)]);
        let drift = of["drift_ns"].as_i64().unwrap() * (percent - 100).signum();
        assert!((9 * MS..=10 * MS).contains(&drift), "{drift}");
        assert_eq!((&of["drifts"], said.len()), (&true.into(), 1));
        let line = format!(" {runs} than the sound over 0.500 s of it");
        assert!(said[0].ends_with(&line), "{said:?}");
    }
}

/// A unit in so many blocks that they cannot all wait to be told what begins
/// at them: nothing is made up of it. A few more than one can.
#[test]
fn more_blocks_than_can_wait_leave_the_timestamps_unmeasured() {
    let stream = scene();
    let frames = mkv::frames(&stream, true);
    for pieces in [20, 60] {
        let (head, rest) = frames[0].split_at(pieces);
        let mut blocks: Vec<Timed<'_>> = head.chunks(1).map(|byte| (0, vec![byte])).collect();
        blocks.push((0, vec![rest]));
        blocks.extend(on_time(&stream, 1).into_iter().skip(1));
        if pieces == 60 {
            // nor of what comes later
            drop(blocks.drain(300..350));
        }
        let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        assert_eq!(of["steps"].as_array().unwrap().len(), 0);
        if pieces == 20 {
            assert_eq!((&of["why_not"], said.len()), (&Value::Null, 0));
            holds(&of, &[("unmatched_blocks", 20), ("blocks", 600)]);
            continue;
        }
        let why = "more blocks than can wait for a unit of the sound went by without one";
        assert_eq!(of["why_not"], why);
        assert_eq!(
            said,
            [format!(
                "timestamps: not held against the sound, since {why}"
            )]
        );
        assert!(of["drift_ns"].is_null() && of["sound_ns"].is_null());
        holds(&of, &[("gaps", 0), ("first_ns", 0)]);
    }
}

/// Blocks that never begin with a unit, and a track of which none has a
/// timestamp: said to be so, and nothing else.
#[test]
fn timestamps_of_no_unit_say_nothing_of_the_sound() {
    let stream = scene();
    let chunks: Vec<Timed<'_>> = stream[1..].chunks(1001).map(|of| (0, vec![of])).collect();
    let (of, said) = stamped(&timed(&chunks[..9], "A_TRUEHD", &[]));
    let why = "no block with a timestamp begins where a unit of the sound does";
    assert_eq!((&of["why_not"], said.len()), (&why.into(), 1));

    let frames = mkv::frames(&stream, true);
    let block = simple(2, 0, Lacing::None, &frames[..1]);
    // a cluster without a timestamp
    let cluster = el(mkv::CLUSTER, &block);
    let file = mkv::file(&[mkv::track(2, AUDIO, "A_TRUEHD", &[])], &[cluster]);
    let (of, said) = stamped(&file);
    assert_eq!(of["why_not"], "no block with a timestamp was read");
    assert_eq!((&of["first_ns"], said.len()), (&Value::Null, 0));
}

/// The frames of the AC-3 family are not looked into: they last what the file
/// says, where it does.
#[test]
fn an_eac3_track_goes_by_the_duration_the_file_states() {
    let stream = fixture("authored-scene.ec3");
    let frames = mkv::frames(&stream, false);
    let mut blocks: Vec<Timed<'_>> = frames
        .chunks(2)
        .enumerate()
        .map(|(k, frames)| (64 * k as i64 + 5, frames.to_vec()))
        .collect();
    let of_32_ms = uint(0x23_e383, 32_000_000);
    let (of, said) = stamped(&timed(&blocks, "A_EAC3", &of_32_ms));
    assert_eq!(of["basis"], "default_duration");
    holds(
        &of,
        &[
            ("sound_ns", frames.len() as i64 * 32 * MS),
            ("blocks", blocks.len() as i64),
            ("gaps", 0),
            ("drift_ns", 0),
        ],
    );
    assert_eq!(
        said,
        ["timestamps: the sound begins at 0.005 s of the file"]
    );

    blocks.remove(3);
    let (of, _) = stamped(&timed(&blocks, "A_EAC3", &of_32_ms));
    holds(&of, &[("gaps", 1), ("gaps_ns", 64 * MS)]);
    holds(&of["steps"][0], &[("sound_ns", 3 * 64 * MS)]);

    let (of, said) = stamped(&timed(&blocks, "A_EAC3", &[]));
    let why = "the file does not say how long a frame of the track is";
    assert_eq!((&of["why_not"], said.len()), (&why.into(), 1));
    holds(&of, &[("first_ns", 5 * MS), ("gaps", 0)]);
}

/// Of many steps the first are listed, and all are counted and summed up. A
/// block without a byte has no sound, and its timestamp counts for nothing.
#[test]
fn many_steps_are_counted_and_not_kept() {
    let stream = scene();
    let mut blocks = on_time(&stream, 1);
    for (k, block) in blocks.iter_mut().enumerate() {
        block.0 += 10 * k as i64;
    }
    blocks.insert(200, (777, vec![&[]]));
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(&of, &[("gaps", 599), ("blocks", 600)]);
    assert_eq!(of["steps"].as_array().unwrap().len(), 256);
    let all = of["gaps_ns"].as_i64().unwrap();
    assert!((5989 * MS..=5991 * MS).contains(&all), "{all}");
    assert_eq!((&of["drifts"], said.len()), (&false.into(), 1));
}
