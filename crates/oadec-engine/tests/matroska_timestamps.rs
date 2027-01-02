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
    scaled(1_000_000, blocks, codec, extra)
}

/// [`timed`], with timestamps in steps of `scale` nanoseconds.
fn scaled(scale: u64, blocks: &[Timed<'_>], codec: &str, extra: &[u8]) -> Vec<u8> {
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
    segment(scale, codec, extra, &clusters)
}

fn segment(scale: u64, codec: &str, extra: &[u8], clusters: &[Vec<u8>]) -> Vec<u8> {
    let track = mkv::track(2, AUDIO, codec, extra);
    let body = [mkv::info(scale), el(mkv::TRACKS, &track), clusters.concat()];
    [mkv::ebml(), el(mkv::SEGMENT, &body.concat())].concat()
}

/// The `timestamps` of a report on `file`, and the lines said of them: the
/// same by any size of read, through a pipe, and from two readers of which
/// now the one is ahead and now the other.
fn stamped(file: &[u8]) -> (Value, Vec<String>) {
    of_file(file, false)
}

/// [`stamped`], of a file that is damaged or cut where it is `faulty`.
fn of_file(file: &[u8], faulty: bool) -> (Value, Vec<String>) {
    let told = |track: &MkvTrack| {
        assert_eq!(track.is_faulty(), faulty);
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

/// Timestamps of a clock that is off: no step from one to the next, and 15 ms
/// in half a second at 3 %. Up to 10 ms no line says it.
#[test]
fn a_clock_that_is_off_is_drift() {
    let stream = scene();
    for (percent, runs) in [(103, "longer"), (97, "shorter"), (102, "")] {
        let mut blocks = on_time(&stream, 6);
        blocks
            .iter_mut()
            .for_each(|(at, _)| *at = *at * percent / 100);
        let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        holds(&of, &[("gaps", 0), ("overlaps", 0)]);
        let drift = of["drift_ns"].as_i64().unwrap();
        let all = 5 * MS * (percent - 100);
        assert!((drift - all).abs() <= MS, "{drift}");
        assert_eq!(of["drifts"], true);
        assert_eq!(said.len(), usize::from(!runs.is_empty()), "{said:?}");
        if runs.is_empty() {
            continue;
        }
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
    let why = "fewer than two blocks with a timestamp begin where a unit of the sound does";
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

/// The frames of the AC-3 family last what they have samples for, whatever the
/// file says of them.
#[test]
fn an_eac3_track_goes_by_its_frames_and_not_by_the_file() {
    let stream = fixture("authored-scene.ec3");
    let frames = mkv::frames(&stream, false);
    let mut blocks: Vec<Timed<'_>> = frames
        .chunks(2)
        .enumerate()
        .map(|(k, frames)| (64 * k as i64 + 5, frames.to_vec()))
        .collect();
    let of_40_ms = uint(0x23_e383, 40_000_000);
    let (of, said) = stamped(&timed(&blocks, "A_EAC3", &of_40_ms));
    assert_eq!(of["basis"], "units");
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

    // a file cut in a laced block has the sound of the frames that are whole
    let whole = timed(&blocks[..4], "A_EAC3", &[]);
    let (last, before) = blocks[..4].split_last().unwrap();
    let left: usize = last.1.iter().map(|frame| frame.len()).sum();
    let cut = &whole[..whole.len() - left + last.1[0].len() + 100];
    let (of, _) = of_file(cut, true);
    holds(
        &of,
        &[("sound_ns", (before.len() as i64 * 2 + 1) * 32 * MS)],
    );

    blocks.remove(3);
    let (of, _) = stamped(&timed(&blocks, "A_EAC3", &of_40_ms));
    holds(&of, &[("gaps", 1), ("gaps_ns", 64 * MS)]);
    holds(&of["steps"][0], &[("sound_ns", 3 * 64 * MS)]);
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

/// The first unit from the `from`th on that has a major sync.
fn synced(frames: &[&[u8]], from: usize) -> usize {
    let found = (from..frames.len()).find(|&k| frames[k][4..7] == [0xf8, 0x72, 0x6f]);
    found.unwrap()
}

/// `blocks` with the one at `at` in blocks of its first `pieces` bytes and
/// one of the rest, all at its time.
fn split<'a>(blocks: &mut Vec<Timed<'a>>, at: usize, pieces: usize) {
    let (ms, frames) = blocks.remove(at);
    let (head, rest) = frames[0].split_at(pieces);
    let bytes = head.chunks(1).chain([rest]).map(|of| (ms, vec![of]));
    blocks.splice(at..at, bytes);
}

/// What `why_not` is there for: with it, there is no measurement at all.
fn holds_nothing(of: &Value) {
    let none = ["gaps", "gaps_ns", "overlaps", "overlaps_ns"];
    holds(of, &none.map(|name| (name, 0)));
    holds(of, &[("stray_timestamps", 0)]);
    assert_eq!(of["steps"].as_array().unwrap().len(), 0, "{of:#}");
    assert!(of["sound_ns"].is_null() && of["drift_ns"].is_null());
    assert_eq!(of["drifts"], false);
}

/// Where too many blocks wait behind a gap, a stray timestamp, and one of
/// which nothing said yet whether it is either, all that was found is taken
/// back. Every block is still one that began with a unit or one that did not.
#[test]
fn blocks_that_wait_in_the_middle_take_back_what_was_measured() {
    let stream = scene();
    let frames = mkv::frames(&stream, true);
    let at = synced(&frames, 20);
    let mut blocks = on_time(&stream, 1);
    blocks[5..].iter_mut().for_each(|(ms, _)| *ms += 20);
    blocks[8].0 += 90;
    blocks[at - 1].0 += 50;
    split(&mut blocks, at, 40);
    // the units are lost right before the one that comes in pieces
    blocks.insert(at, (blocks[at].0, vec![&[0; 10]]));
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    let why = "more blocks than can wait for a unit of the sound went by without one";
    assert_eq!((&of["why_not"], said.len()), (&why.into(), 1));
    holds_nothing(&of);
    let told = of["blocks"].as_i64().unwrap() + of["unmatched_blocks"].as_i64().unwrap();
    assert_eq!(told, blocks.len() as i64);
}

/// The blocks inside a unit that has begun do not wait for one: however many
/// there are, the timestamps around it are held against the sound.
#[test]
fn a_unit_in_many_blocks_is_one_unit() {
    let stream = scene();
    for (stray, at) in [(0, 10), (2, 12)] {
        let mut blocks = on_time(&stream, 1);
        blocks[5..].iter_mut().for_each(|(ms, _)| *ms += 20);
        if stray > 0 {
            blocks[8].0 += 90;
            blocks[11].0 += 50;
        }
        split(&mut blocks, at, 40);
        let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        assert_eq!(of["why_not"], Value::Null);
        holds(
            &of,
            &[
                ("gaps", 1),
                ("stray_timestamps", stray),
                ("blocks", 600),
                ("unmatched_blocks", 40),
            ],
        );
        let long = of["gaps_ns"].as_i64().unwrap();
        assert!((long - 20 * MS).abs() <= MS, "{long}");
    }
    // the first unit, which has to be found first
    let mut blocks = on_time(&stream, 1);
    let (_, first) = blocks.remove(0);
    let len = first[0].len().div_ceil(36);
    let pieces: Vec<Timed<'_>> = first[0].chunks(len).map(|of| (0, vec![of])).collect();
    let more = pieces.len() as i64 - 1;
    assert!(more > 32);
    blocks.splice(0..0, pieces);
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!((&of["why_not"], said.len()), (&Value::Null, 0));
    holds(&of, &[("blocks", 600), ("unmatched_blocks", more)]);
}

/// Up to 32 blocks wait, the one of them that begins with the unit among
/// them. Blocks of bytes that are certainly in no unit do not.
#[test]
fn thirty_two_blocks_can_wait() {
    let stream = scene();
    for (pieces, waits) in [(31, true), (32, false)] {
        let mut blocks = on_time(&stream, 1);
        split(&mut blocks, 0, pieces);
        let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        assert_eq!(of["why_not"].is_null(), waits, "{pieces}");
    }
    let mut blocks = vec![(0, vec![&[0x55; 100][..]]); 1000];
    blocks.extend(on_time(&stream, 1));
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!(of["why_not"], Value::Null);
    holds(&of, &[("blocks", 600), ("unmatched_blocks", 1000)]);
}

/// A unit that says it is longer than the ones behind it are together takes
/// none of their timestamps with it: what is wrong with those is told where it
/// is.
#[test]
fn a_unit_of_a_wrong_length_hides_no_gap() {
    let stream = fixture("truehd-20-44k.thd");
    let units = mkv::frames(&stream, true);
    let all = units.len();
    let bad = all + 18;
    let mut long = units[18].to_vec();
    let old = long[0] ^ long[1];
    (long[0], long[1]) = (long[0] & 0xf0 | 0x0f, 0xff);
    long[2] ^= old ^ long[0] ^ long[1];
    long[4] ^= 1;
    let mut later = 0;
    let blocks: Vec<Timed<'_>> = (0..3 * all)
        .map(|k| {
            later += match k.checked_sub(bad) {
                Some(5) => 200,
                Some(20) => -200,
                _ => 0,
            };
            let unit = if k == bad { &long[..] } else { units[k % all] };
            ((k * 40_000 / 44_100) as i64 + later, vec![unit])
        })
        .collect();
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!(of["why_not"], Value::Null);
    holds(&of, &[("gaps", 1), ("overlaps", 1)]);
    let gap = of["gaps_ns"].as_i64().unwrap() - of["overlaps_ns"].as_i64().unwrap();
    // the units that were lost with it
    assert!((0..=20 * MS).contains(&gap), "{of:#}");
}

/// AC-3 syncframes of the least bytes there are, 128, with nothing in them.
fn small(count: usize) -> Vec<u8> {
    let mut frame = [0x80; 128];
    frame[..8].copy_from_slice(&[0x0b, 0x77, 0, 0, 0, 0x40, 0x40, 0]);
    frame.repeat(count)
}

/// Bytes that are no syncframe lie before the frames of a track or between
/// them, and the frames behind them are all counted. A header that is wrong
/// asks for a long frame, and the ones that lie in that are the sound.
#[test]
fn syncframes_are_found_behind_bytes_that_are_none() {
    let stream = fixture("authored-scene.ec3");
    let frames = &mkv::frames(&stream, false)[..35];
    let fake = |bytes: usize| {
        let [.., high, low] = (bytes / 2 - 1).to_be_bytes();
        [0x0b, 0x77, high, low, 0x3f, 0x80, 0, 0]
    };
    for (what, at, junk, lost) in [
        ("15 bytes in front", 0, vec![0; 15], 0),
        ("31 bytes between", 5, vec![0; 31], 1),
        ("47 bytes between", 5, vec![0; 47], 1),
        ("a header of 4096", 0, fake(4096).to_vec(), 0),
        ("a header of 4094", 0, fake(4094).to_vec(), 0),
    ] {
        // in front of the frame, in its block
        let first = [&junk[..], frames[at]].concat();
        let blocks: Vec<Timed<'_>> = (0..35)
            .map(|k| {
                let bytes = if k == at { &first[..] } else { frames[k] };
                (k as i64 * 32, vec![bytes])
            })
            .collect();
        let (of, said) = stamped(&timed(&blocks, "A_EAC3", &[]));
        assert_eq!(of["why_not"], Value::Null, "{what}");
        // the frame before the bytes has no sync word behind it
        holds(
            &of,
            &[
                ("blocks", 34 - lost),
                ("unmatched_blocks", 1 + lost),
                ("sound_ns", (35 - lost) * 32 * MS),
                ("gaps", lost),
                ("gaps_ns", lost * 32 * MS),
                ("overlaps", 0),
            ],
        );
        assert_eq!(said.len() as i64, lost, "{what}: {said:?}");
    }
}

/// Half a second is missing behind the first frame, and a header that is wrong
/// stands before it: as many frames as there can be lie in what it asks for.
#[test]
fn a_gap_behind_a_header_that_is_wrong_is_told() {
    let sound = small(50);
    let fake = [0x0b, 0x77, 7, 0xfe, 0x3f, 0x80, 0, 0];
    let mut blocks: Vec<Timed<'_>> = vec![(0, vec![&fake])];
    for (k, frame) in sound.chunks(128).enumerate() {
        let later = if k == 0 { 0 } else { 500 };
        blocks.push((k as i64 * 32 + later, vec![frame]));
    }
    let (of, _) = stamped(&timed(&blocks, "A_AC3", &[]));
    assert_eq!(of["why_not"], Value::Null);
    holds(
        &of,
        &[
            ("gaps", 1),
            ("gaps_ns", 500 * MS),
            ("drift_ns", 0),
            ("blocks", 50),
            ("unmatched_blocks", 1),
            ("sound_ns", 1600 * MS),
        ],
    );
    assert_eq!(of["steps"][0]["track_offset"], 8 + 128);

    // the header in the block of the first frame, whose timestamp is then of
    // no frame, and says when the sound begins all the same
    let first = [&fake[..], &sound[..128]].concat();
    let mut blocks = blocks.split_off(1);
    blocks[0].1 = vec![&first];
    let (of, _) = stamped(&timed(&blocks, "A_AC3", &[]));
    holds(
        &of,
        &[
            ("gaps", 1),
            ("gaps_ns", 500 * MS),
            ("drift_ns", 0),
            ("blocks", 49),
            ("sound_ns", 1600 * MS),
        ],
    );
    // and of a first frame that is none the time is missing
    let mut broken = sound[..128].to_vec();
    broken[0] ^= 1;
    blocks[0].1 = vec![&broken];
    let (of, _) = stamped(&timed(&blocks, "A_AC3", &[]));
    holds(&of, &[("gaps", 1), ("gaps_ns", 532 * MS), ("blocks", 49)]);

    // blocks of a byte of which none begins like a frame are no reason
    let mut blocks = vec![(0, vec![&[0x55][..]]); 50];
    blocks.extend(sound.chunks(128).map(|frame| (0, vec![frame])));
    let (of, _) = stamped(&timed(&blocks[..52], "A_AC3", &[]));
    assert_eq!(of["why_not"], Value::Null);
    holds(&of, &[("blocks", 2), ("unmatched_blocks", 50)]);
    // and more than can wait of those that do are one
    let mut blocks: Vec<Timed<'_>> = vec![(0, vec![&fake])];
    blocks.extend(vec![(0, vec![&[0x0b, 0x77][..]]); 1200]);
    blocks.extend(sound.chunks(128).map(|frame| (0, vec![frame])));
    let (of, said) = stamped(&timed(&blocks, "A_AC3", &[]));
    let why = "more blocks than can wait for a unit of the sound went by without one";
    assert_eq!((&of["why_not"], said.len()), (&why.into(), 1));
    holds_nothing(&of);
}

/// A unit the track is cut in is none, and its timestamp says nothing.
#[test]
fn a_unit_that_is_cut_is_no_unit() {
    let stream = scene();
    let mut blocks = on_time(&stream, 1);
    blocks.truncate(6);
    let last = blocks[5].1[0];
    blocks[5] = (504, vec![&last[..last.len() - 4]]);
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(
        &of,
        &[
            ("blocks", 5),
            ("unmatched_blocks", 1),
            ("gaps", 0),
            ("sound_ns", 5 * 40 * 1_000_000_000 / 48_000),
        ],
    );
    assert!(said.is_empty(), "{said:?}");
}

/// The syncframes of an authored scene, 32 ms each, at the times `at` gives of
/// the milliseconds of sound before them.
fn clocked(stream: &[u8], at: impl Fn(i64) -> i64) -> Vec<Timed<'_>> {
    let frames = mkv::frames(stream, false).into_iter().enumerate();
    frames
        .map(|(k, frame)| (at(k as i64 * 32), vec![frame]))
        .collect()
}

/// A clock that is off by more than a step of the timestamps from one block to
/// the next is drift all the same: sound for film speed in a file at that of
/// PAL, and the other way about.
#[test]
fn drift_of_more_than_a_step_a_block_is_drift() {
    let stream = fixture("authored-scene.ec3");
    let slow = |ms: i64| (ms * 25 + 12) / 24;
    let fast = |ms: i64| (ms * 24 + 12) / 25;
    for (blocks, runs) in [
        (clocked(&stream, slow), "longer"),
        (clocked(&stream, fast), "shorter"),
    ] {
        let long = (blocks.last().unwrap().0 - (blocks.len() as i64 - 1) * 32) * MS;
        let (of, said) = stamped(&timed(&blocks, "A_EAC3", &[]));
        holds(&of, &[("gaps", 0), ("overlaps", 0), ("drift_ns", long)]);
        holds(&of, &[("stray_timestamps", 0)]);
        assert_eq!((&of["drifts"], said.len()), (&true.into(), 1), "{said:?}");
        assert!(said[0].contains(&format!(" {runs} than the sound")));
    }

    // what is missing in the middle is a gap where it is, and a timestamp
    // that is wrong is a stray one
    let mut blocks = clocked(&stream, slow);
    let all = blocks.len();
    blocks.drain(40..43);
    blocks[20].0 += 300;
    let (of, _) = stamped(&timed(&blocks, "A_EAC3", &[]));
    holds(
        &of,
        &[("gaps", 1), ("overlaps", 0), ("stray_timestamps", 1)],
    );
    holds(&of["steps"][0], &[("sound_ns", 40 * 32 * MS)]);
    let gap = of["gaps_ns"].as_i64().unwrap();
    assert!((gap - 100 * MS).abs() <= 2 * MS, "{gap}");
    let drift = (slow((all as i64 - 1) * 32) - (all as i64 - 4) * 32) * MS - gap;
    holds(&of, &[("drift_ns", drift)]);

    // a thousandth, in timestamps of a microsecond: a step at every block
    let blocks = clocked(&stream, |ms| ms * 1001);
    let (of, _) = stamped(&scaled(1000, &blocks, "A_EAC3", &[]));
    let drift = (blocks.len() as i64 - 1) * 32_000;
    holds(&of, &[("gaps", 0), ("drift_ns", drift)]);
    assert_eq!(of["drifts"], true);
}

/// Too few steps, steps at odd distances, and steps the timestamps follow the
/// sound between are gaps, each of them, and so is a unit that is missing
/// however evenly more of them are.
#[test]
fn steps_that_are_no_clock_are_gaps() {
    let stream = fixture("authored-scene.ec3");
    let gaps = |blocks: &[Timed<'_>]| {
        let (of, _) = stamped(&timed(blocks, "A_EAC3", &[]));
        holds(&of, &[("overlaps", 0), ("stray_timestamps", 0)]);
        let sum: i64 = of["steps"]
            .as_array()
            .unwrap()
            .iter()
            .fold(0, |sum, step| sum + step["length_ns"].as_i64().unwrap());
        let places = of["steps"].as_array().unwrap().iter();
        assert!(places.map(|step| step["offset"].as_u64()).is_sorted());
        assert_eq!(of["gaps_ns"], sum);
        (of["gaps"].as_i64().unwrap(), sum / MS)
    };
    // 2 ms at each of so many blocks, and one that is late by more
    for (steps, want) in [(7, 7), (8, 0)] {
        let blocks = clocked(&stream, |ms| ms + 2 * (ms / 32).min(steps));
        assert_eq!(gaps(&blocks), (want, 2 * want), "{steps}");
        let mut blocks = blocks;
        blocks[20..].iter_mut().for_each(|(at, _)| *at += 40);
        assert_eq!(gaps(&blocks), (want + 1, 2 * want + 40), "{steps}");
        // and one among the first of them
        blocks[4..].iter_mut().for_each(|(at, _)| *at += 40);
        assert!(gaps(&blocks).1 >= 80, "{steps}");
    }
    // 10 ms at every fifth block
    let blocks = clocked(&stream, |ms| ms + 10 * (ms / 160));
    assert_eq!(
        gaps(&blocks),
        (blocks.len() as i64 / 5, blocks.len() as i64 / 5 * 10)
    );
    // the timestamps behind the steps on one line, and those before them not
    let blocks = clocked(&stream, |ms| match ms / 32 {
        0 => 0,
        k => ms + 2 + 8 * ((k - 1) / 4),
    });
    let steps = (blocks.len() as i64 + 2) / 4;
    assert_eq!(gaps(&blocks), (steps, 8 * steps - 6));
    // 3 ms where it is not even
    let at = [3, 5, 6, 11, 12, 20, 21, 30, 32, 33, 45, 50];
    let blocks = clocked(&stream, |ms| {
        ms + 3 * at.iter().filter(|&&k| k * 32 <= ms).count() as i64
    });
    assert_eq!(gaps(&blocks), (12, 36));
    // every second frame is gone
    let mut k = 0;
    let mut blocks = clocked(&stream, |ms| ms);
    blocks.retain(|_| {
        k += 1;
        k % 2 == 1
    });
    let all = blocks.len() as i64 - 1;
    assert_eq!(gaps(&blocks), (all, 32 * all));
}

/// A timestamp that leaves the line is a step where the next one is on the new
/// line, or further off the same way. Where the next one turns back it is a
/// stray one, and the next is held against the line it left.
#[test]
fn a_step_is_borne_out_by_the_next_timestamp() {
    let stream = fixture("authored-scene.ec3");
    for (off, stray, steps) in [
        // it turns back, past the line or not so far, and stays there
        (&[50, -200, -200][..], 1, &[-200][..]),
        (&[50, 20, 20], 1, &[20]),
        (&[-50, 200, 200], 1, &[200]),
        (&[-50, -20, -20], 1, &[-20]),
        // it turns back again and again, and comes home or does not
        (&[50, -50, 50, -50, 0], 4, &[]),
        (&[50, -200, 90, 90], 2, &[90]),
        // on both lines, so the sound need not have moved
        (&[2, 1, 0], 1, &[]),
        // one tick is no turn
        (&[50, 49, 50, 49], 0, &[50]),
        // further the same way
        (&[50, 80, 80], 0, &[50, 30]),
        (&[-50, -80, -80], 0, &[-50, -30]),
        (&[50, 80, 50, 50], 1, &[50]),
        // back to where it was, each way with a second to bear it out
        (&[50, 50, 0, 0], 0, &[50, -50]),
    ] {
        let at = |ms: i64| {
            let k = (ms / 32 - 10).min(off.len() as i64 - 1);
            ms + usize::try_from(k).map_or(0, |k| off[k])
        };
        let (of, _) = stamped(&timed(&clocked(&stream, at), "A_EAC3", &[]));
        holds(&of, &[("stray_timestamps", stray)]);
        let found: Vec<i64> = of["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["length_ns"].as_i64().unwrap() / MS)
            .collect();
        assert_eq!(found, steps, "{off:?}");
        assert!(of["drift_ns"].as_i64().unwrap().abs() <= MS, "{off:?}");
    }
}

/// Nothing is behind the last timestamp: where it leaves the line, that counts
/// as a step, and the step has the last timestamp of the track.
#[test]
fn the_last_timestamp_is_taken_at_its_word() {
    let stream = fixture("authored-scene.ec3");
    for (last, stray, step) in [([0, 50], 0, 50), ([0, -50], 0, -50), ([50, -200], 1, -200)] {
        let mut blocks = clocked(&stream, |ms| ms);
        let from = blocks.len() - 2;
        for (block, off) in blocks[from..].iter_mut().zip(last) {
            block.0 += off;
        }
        let (of, _) = stamped(&timed(&blocks, "A_EAC3", &[]));
        holds(&of, &[("stray_timestamps", stray), ("drift_ns", 0)]);
        assert_eq!(of["steps"].as_array().unwrap().len(), 1);
        holds(&of["steps"][0], &[("length_ns", step * MS)]);
        assert_eq!(of["steps"][0]["timestamp_ns"], of["last_ns"]);
    }
}

/// A unit says it is as long as one can be, and more blocks lie in that than
/// wait elsewhere: a gap among them and an overlap that makes up for it are
/// both told.
#[test]
fn no_block_in_a_unit_of_a_wrong_length_is_left_out() {
    let stream = fixture("truehd-20-44k.thd");
    let units = mkv::frames(&stream, true);
    let all = units.len();
    let bad = all + 18;
    let mut long = units[18].to_vec();
    let old = long[0] ^ long[1];
    (long[0], long[1]) = (long[0] & 0xf0 | 0x0f, 0xff);
    long[2] ^= old ^ long[0] ^ long[1];
    long[4] ^= 1;
    let blocks: Vec<Timed<'_>> = (0..3 * all)
        .map(|k| {
            let later = if (bad + 38..bad + 55).contains(&k) {
                200
            } else {
                0
            };
            let unit = if k == bad { &long[..] } else { units[k % all] };
            ((k * 40_000 / 44_100) as i64 + later, vec![unit])
        })
        .collect();
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!(of["why_not"], Value::Null);
    let steps = of["steps"].as_array().unwrap();
    let long: Vec<i64> = steps
        .iter()
        .map(|of| of["length_ns"].as_i64().unwrap() / MS)
        .collect();
    assert!(long.iter().any(|ms| (199..=215).contains(ms)), "{long:?}");
    assert!(long.iter().any(|ms| (-201..=-199).contains(ms)), "{long:?}");
}

/// Where more blocks begin in a unit of a wrong length than can wait, the ones
/// that came first are kept: they are nearest to where the units go on. Those
/// of the unit it ends in wait for the end of that.
#[test]
fn the_first_blocks_in_a_unit_of_a_wrong_length_wait() {
    let stream = fixture("truehd-20-44k.thd");
    let units = mkv::frames(&stream, true);
    let all = units.len();
    let sync = all
        + (1..all)
            .find(|&k| units[k][4..8] == *b"\xf8\x72\x6f\xba")
            .unwrap_or(all);
    let bad = sync - 1;
    let after = |k: usize| units[k % all].len();
    for (words, small) in [(0xfff, 1100), (after(bad) / 2 + 30, 0)] {
        let mut long = units[bad % all].to_vec();
        let old = long[0] ^ long[1];
        long[0] = long[0] & 0xf0 | (words >> 8) as u8;
        long[1] = (words & 0xff) as u8;
        long[2] ^= old ^ long[0] ^ long[1];
        long[4] ^= 1;
        let mut blocks: Vec<Timed<'_>> = (0..sync + all)
            .map(|k| {
                let later = if k < sync { 0 } else { 200 };
                let unit = if k == bad { &long[..] } else { units[k % all] };
                ((k * 40_000 / 44_100) as i64 + later, vec![unit])
            })
            .collect();
        let begins: usize = blocks[..sync].iter().map(|of| of.1[0].len()).sum();
        // the units behind the first, or that one, in blocks of a byte
        let from = if small > 0 { sync + 1 } else { sync };
        let mut to = from + 1;
        while (from..to).map(after).sum::<usize>() < small {
            to += 1;
        }
        for k in (from..to).rev() {
            split(&mut blocks, k, after(k) - 1);
        }
        let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
        assert_eq!(of["why_not"], Value::Null, "{words}");
        let first = &of["steps"][0];
        assert_eq!(first["track_offset"], begins, "{words}: {of}");
        assert!((199..=202).contains(&(first["length_ns"].as_i64().unwrap() / MS)));
    }
}

/// A unit longer than 1024 bytes in blocks of one: those that cannot wait are
/// inside it, and nothing is made of them.
#[test]
fn a_unit_in_more_blocks_than_can_wait_is_one_unit() {
    let stream = fixture("authored-scene.mlp");
    let frames = mkv::frames(&stream, true);
    let at = (1..frames.len()).find(|&k| frames[k].len() > 1100).unwrap();
    let mut blocks: Vec<Timed<'_>> = (0..at + 50)
        .map(|k| ((k * 40_000 / 48_000) as i64, vec![frames[k]]))
        .collect();
    let long = frames[at].len() as i64;
    split(&mut blocks, at, frames[at].len() - 1);
    let (of, _) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!(of["why_not"], Value::Null);
    holds(
        &of,
        &[("gaps", 0), ("overlaps", 0), ("stray_timestamps", 0)],
    );
    holds(
        &of,
        &[("blocks", at as i64 + 50), ("unmatched_blocks", long - 1)],
    );
}

/// The step is that of the timestamps of the blocks, where the clusters of
/// the file count in longer ones.
#[test]
fn a_track_that_counts_finer_than_the_clusters_has_its_own_step() {
    let stream = scene();
    let blocks: Vec<Vec<u8>> = on_time(&stream, 6)
        .iter()
        .enumerate()
        .map(|(k, (ms, frames))| {
            let late = if k < 10 { 500 } else { 1000 };
            simple(2, (ms + late) as i16, Lacing::Ebml, frames)
        })
        .collect();
    let finer = el(0x23_314f, &0.001f64.to_be_bytes());
    let clusters = [mkv::cluster(0, &blocks)];
    let (of, said) = stamped(&segment(1_000_000_000, "A_TRUEHD", &finer, &clusters));
    holds(
        &of,
        &[
            ("tick_ns", MS),
            ("first_ns", 500 * MS),
            ("gaps", 1),
            ("gaps_ns", 500 * MS),
            ("drift_ns", 0),
        ],
    );
    assert_eq!(said.len(), 2, "{said:?}");
}

/// The first and the last timestamp are those of blocks with sound: not of
/// one without a byte, at the end or ahead of damage, nor of one the file is
/// cut at the start of.
#[test]
fn a_block_without_a_byte_is_neither_the_first_nor_the_last() {
    let stream = scene();
    let sound = on_time(&stream, 6);
    let mut blocks = sound.clone();
    blocks.push((999_000, vec![&[]]));
    let last = sound.last().unwrap().0 * MS;
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(&of, &[("first_ns", 0), ("last_ns", last), ("blocks", 100)]);
    assert!(said.is_empty(), "{said:?}");

    let empty = mkv::cluster(0, &[simple(2, 999, Lacing::None, &[&[]])]);
    // two frames, of which the first is longer than the block
    let damaged = mkv::cluster(0, &[el(SIMPLE_BLOCK, &[0x82, 0, 0, 2, 1, 0xfe, 0])]);
    let good: Vec<Vec<u8>> = sound
        .iter()
        .map(|(ms, frames)| mkv::cluster(*ms as u64, &[simple(2, 0, Lacing::Ebml, frames)]))
        .collect();
    let clusters = [vec![empty, damaged], good].concat();
    let (of, said) = of_file(&segment(1_000_000, "A_TRUEHD", &[], &clusters), true);
    holds(&of, &[("first_ns", 0), ("last_ns", last), ("blocks", 100)]);
    assert!(
        !said.iter().any(|line| line.starts_with("timestamps")),
        "{said:?}"
    );

    let blocks = [
        sound[0].clone(),
        sound[1].clone(),
        (999, sound[2].1.clone()),
    ];
    let mut file = timed(&blocks, "A_TRUEHD", &[]);
    let bytes: usize = sound[2].1.iter().map(|frame| frame.len()).sum();
    file.truncate(file.len() - bytes);
    let (of, _) = of_file(&file, true);
    holds(&of, &[("last_ns", 5 * MS), ("blocks", 2)]);
}

/// One timestamp that is held against the sound says nothing of what the
/// others do: with others there it is not measured, and by itself it has no
/// drift.
#[test]
fn one_timestamp_measures_nothing() {
    let stream = scene();
    let frames = mkv::frames(&stream, true);
    let mut blocks: Vec<Timed<'_>> = vec![(0, vec![frames[0]])];
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    assert_eq!((&of["why_not"], said.len()), (&Value::Null, 0));
    assert!(of["drift_ns"].is_null());
    holds(&of, &[("blocks", 1), ("sound_ns", 833_333)]);

    // each from the middle of a unit to the middle of the next
    let rest = &stream[frames[0].len()..];
    let mut from = frames[1].len() / 2;
    blocks[0].1.push(&rest[..from]);
    for (k, pair) in frames[1..75].windows(2).enumerate() {
        let len = pair[0].len() - pair[0].len() / 2 + pair[1].len() / 2;
        blocks.push((5000 * (k as i64 + 1), vec![&rest[from..from + len]]));
        from += len;
    }
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    let why = "fewer than two blocks with a timestamp begin where a unit of the sound does";
    assert_eq!((&of["why_not"], said.len()), (&why.into(), 1));
    holds_nothing(&of);
    holds(&of, &[("blocks", 1), ("unmatched_blocks", 73)]);
}

/// A line for each: where it begins, the gaps, the overlaps, and the drift.
/// Drift is told in a line above 10 ms and in the report at any length, and
/// what is shorter than a millisecond is not told as none.
#[test]
fn each_thing_there_is_to_say_has_a_line() {
    let stream = scene();
    let mut blocks = on_time(&stream, 6);
    for (k, (ms, _)) in blocks.iter_mut().enumerate() {
        *ms += 40 + *ms * 3 / 100;
        *ms += if k < 30 { 0 } else { 20 };
        *ms -= if k < 60 { 0 } else { 5 };
    }
    let (of, said) = stamped(&timed(&blocks, "A_TRUEHD", &[]));
    holds(&of, &[("gaps", 1), ("overlaps", 1)]);
    let begins = [
        "the sound begins at 0.040 s",
        "1 gap",
        "1 overlap",
        "they run",
    ];
    assert_eq!(said.len(), 4, "{said:?}");
    for (line, begin) in said.iter().zip(begins) {
        assert!(line.starts_with(&format!("timestamps: {begin}")), "{line}");
    }

    let mut blocks = on_time(&stream, 6);
    for (k, (at, _)) in blocks.iter_mut().enumerate() {
        *at = *at * 1000 - 100 + if k < 30 { 0 } else { 100 };
    }
    let (_, said) = stamped(&scaled(1000, &blocks, "A_TRUEHD", &[]));
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].ends_with(" begins at -0.0001 s of the file"));
    assert!(said[1].contains("1 gap in the sound, 0.0001 s in all"));
}
