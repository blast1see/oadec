//! The units followed here are the ones the decoder is given, however the
//! stream is damaged and cut into reads.

use std::path::Path;

use oadec_truehd::{Extractor, MajorSync};

use super::*;

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
    std::fs::read(dir.join(name)).unwrap()
}

fn mark(track_offset: u64) -> Mark {
    Mark {
        track_offset,
        offset: 1000 + track_offset,
        timestamp_ns: Some(0),
        frames: 1,
    }
}

/// Numbers that are the same on every run.
struct Draws(u64);

impl Draws {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

/// `stream` to its end in reads of up to `most` bytes, with a block at each of
/// `places`.
fn followed(stream: &[u8], places: &[u64], most: usize, draws: &mut Draws) -> Stamps {
    let mut stamps = Stamps::of_truehd();
    let mut at = 0;
    let ends = places.iter().map(|&k| k as usize).chain([stream.len()]);
    for (k, end) in ends.enumerate() {
        while at < end {
            let n = (1 + draws.below(most)).min(end - at);
            stamps.read(&stream[at..at + n]);
            at += n;
        }
        if k < places.len() {
            stamps.mark(mark(places[k]));
        }
    }
    stamps.finish();
    stamps
}

/// Every unit the decoder takes from `stream`, to its end, is met where it
/// begins, and no other: a stamp at each is matched, and the sound is that of
/// so many units. How many, how often the stream was lost, and what is left
/// at its end.
fn agrees(stream: &[u8], samples: u64, rate: u64, draws: &mut Draws, what: &str) -> [u64; 3] {
    let mut extractor = Extractor::new();
    extractor.push(stream);
    let mut places = Vec::new();
    while let Some(unit) = extractor.next_unit().unwrap() {
        places.push(unit.offset);
    }
    let left = extractor
        .finish_with(|unit| places.push(unit.offset))
        .unwrap();
    let units = places.len() as u64;
    let ns = (units * samples * 1_000_000_000 / rate) as i64;
    for most in [1, 90, 5000, usize::MAX] {
        let line = followed(stream, &places, most, draws).line;
        let found = (line.found.blocks, line.found.unmatched_blocks);
        assert_eq!(found, (units, 0), "{what}, up to {most}");
        assert_eq!(line.sound.ns(), ns, "{what}, up to {most}");
        // where no block ends a read
        let line = followed(stream, &[], most, draws).line;
        assert_eq!(line.sound.ns(), ns, "{what}, up to {most}");
    }
    [units, extractor.stats.resyncs, left]
}

/// The first units of a stream, up to one with a major sync behind `len` bytes.
fn first_of(name: &str, len: usize) -> Vec<u8> {
    let mut stream = fixture(name);
    let mut extractor = Extractor::new();
    extractor.push(&stream);
    while let Some(unit) = extractor.next_unit().unwrap() {
        if unit.has_major_sync && unit.offset as usize >= len {
            stream.truncate(unit.offset as usize);
            break;
        }
    }
    stream
}

const FIXTURES: [(&str, u64, u64); 4] = [
    ("truehd-20-44k.thd", 40, 44_100),
    ("truehd-51-88k.thd", 80, 88_200),
    ("mlp-51-96k.mlp", 80, 96_000),
    ("truehd-20-192k.thd", 160, 192_000),
];

/// Sets the length of the unit `au` to `words`, and its parity right again.
fn relength(au: &mut [u8], words: u16) {
    let old = [au[0], au[1]];
    au[0] = au[0] & 0xf0 | (words >> 8) as u8;
    au[1] = words as u8;
    let off = old[0] ^ old[1] ^ au[0] ^ au[1];
    // the timing word takes what the length changed
    au[2] ^= off;
}

/// 5 000 streams, damaged, cut, and mixed with what is none of theirs.
#[test]
fn the_units_followed_are_the_units_of_the_decoder() {
    let mut draws = Draws(0x9e37_79b9_7f4a_7c15);
    let [mut lost, mut cut] = [0; 2];
    let streams = FIXTURES.map(|(name, samples, rate)| (first_of(name, 1500), samples, rate));
    for round in 0..5000 {
        let (whole, samples, rate) = &streams[round % 4];
        let other = &streams[if round % 4 == 2 { 0 } else { 2 }].0;
        // the first units say what stream it is
        let mut stream = whole.repeat(3);
        for _ in 0..draws.below(6) {
            let at = whole.len() + draws.below(stream.len() - whole.len());
            match draws.below(6) {
                0 => stream[at] ^= 1 << draws.below(8),
                1 => drop(stream.drain(at..(at + 1 + draws.below(300)).min(stream.len()))),
                2 => drop(stream.splice(at..at, whole[4..8].iter().copied())),
                3 => drop(stream.splice(at..at, other.iter().copied())),
                4 => drop(stream.splice(at..at, vec![0x55; draws.below(200)])),
                _ if at + 4 < stream.len() => {
                    relength(&mut stream[at..], draws.below(4096) as u16);
                }
                _ => {}
            }
            if stream.len() <= whole.len() {
                break;
            }
        }
        if draws.below(2) == 0 {
            stream.truncate(stream.len() - draws.below(400).min(stream.len() - 1));
        }
        let what = format!("stream {round}");
        let [_, resyncs, left] = agrees(&stream, *samples, *rate, &mut draws, &what);
        lost += resyncs;
        cut += u64::from(left > 0);
    }
    assert!(lost > 2000 && cut > 1000, "{lost} {cut}");
}

/// The unit two bytes behind the end of another is found, and a stream of the
/// other format between two of them is not taken for the track.
#[test]
fn a_unit_is_found_right_behind_bytes_that_are_none() {
    let mut draws = Draws(1);
    let whole = fixture("truehd-20-44k.thd");
    let other = fixture("mlp-51-96k.mlp");
    for between in [&[0, 0][..], &[&[0, 0], &other[..]].concat()] {
        let stream = [&whole, between, &whole].concat();
        let what = format!("{} bytes", between.len());
        let [_, lost, _] = agrees(&stream, 40, 44_100, &mut draws, &what);
        assert!(lost > 0, "{what}");
    }
}

/// What only the end of the stream tells: a length that is wrong and asks for
/// more than there is, a unit that is cut, and one so short that a major sync
/// is not looked at before it is all there is.
#[test]
fn the_end_of_the_stream_is_read_as_the_decoder_reads_it() {
    let mut draws = Draws(2);
    let whole = fixture("truehd-51-88k.thd");
    let mut extractor = Extractor::new();
    extractor.push(&whole);
    let units: Vec<Vec<u8>> = std::iter::from_fn(|| extractor.next_unit().unwrap())
        .map(|unit| unit.bytes)
        .take(6)
        .collect();
    let mut agrees = |stream: &[u8], what| agrees(stream, 80, 88_200, &mut draws, what);

    let mut long = units[1].clone();
    relength(&mut long, 4095);
    let stream = [&units[0][..], &long, &units[..3].concat()].concat();
    assert_eq!(agrees(&stream, "a wrong length"), [4, 1, 0]);

    let mut stream = units.concat();
    stream.truncate(stream.len() - 4);
    let left = units[5].len() as u64 - 4;
    assert_eq!(agrees(&stream, "a cut unit"), [5, 0, left]);

    // no segment is in the unit, which is nothing to the framing
    let sync = MajorSync::parse(&units[0][4..]).unwrap();
    let head = 4 + sync.len_bytes + 2 * usize::from(sync.substreams);
    let mut short = units[0][..head].to_vec();
    for at in (4 + sync.len_bytes..head).step_by(2) {
        short[at] &= 0x7f;
    }
    relength(&mut short, (head / 2) as u16);
    let odd = short[..4].iter().chain(&short[4 + sync.len_bytes..]);
    let odd = odd.fold(0, |all, byte| all ^ byte);
    short[3] ^= (odd >> 4 ^ odd ^ 0xf) & 0xf;
    assert!(short.len() < 68);
    let stream = [&[0x55; 10][..], &short].concat();
    assert_eq!(agrees(&stream, "a short unit"), [1, 0, 0]);
}

/// A major sync of a rate there is none of begins a unit like any other: how
/// long that sounds is not known, and it adds nothing.
#[test]
fn a_unit_of_a_reserved_rate_is_a_unit() {
    let whole = first_of("truehd-51-88k.thd", 1);
    let mut reserved = whole.clone();
    reserved[8] = reserved[8] & 0x0f | 0x60;
    let sync = MajorSync::parse(&whole[4..]).unwrap();
    // the checksum of the longest major sync there is
    let end = 4 + sync.len_bytes - 2;
    let crc = oadec_bits::CRC16_MAJOR_SYNC.update_bytes(0, &reserved[4..end]);
    reserved[end..end + 2].copy_from_slice(&crc.to_be_bytes());
    let found = MajorSync::parse(&reserved[4..]).unwrap();
    assert!(found.crc_ok && found.sampling_frequency().is_none());

    let stream = [&whole[..], &reserved, &whole].concat();
    let mut extractor = Extractor::new();
    extractor.push(&stream);
    let mut places = Vec::new();
    while let Some(unit) = extractor.next_unit().unwrap() {
        places.push(unit.offset);
    }
    let found = followed(&stream, &places, 100, &mut Draws(3)).found();
    let units = places.len() as u64;
    assert_eq!((found.blocks, found.unmatched_blocks), (units, 0));
    assert_eq!(units % 3, 0);
    let ns = units / 3 * 2 * 80 * 1_000_000_000 / 88_200;
    assert_eq!(found.sound_ns, Some(ns as i64));
}

/// Of two blocks at one place the first has no byte, and so no sound: the
/// unit there is the second one's.
#[test]
fn a_block_without_a_byte_gives_way_to_the_next() {
    let ms = 1_000_000;
    let mut stamps = Stamps::of_ac3();
    stamps.count_in(ms);
    let frame = &syncframes("authored-scene.ec3")[0];
    let long = frame.len() as u64;
    for (k, timestamp_ms, bytes) in [(0, 0, 1), (1, 9, 0), (1, 32, 1), (2, 64, 1)] {
        stamps.mark(Mark {
            timestamp_ns: Some(timestamp_ms * ms as i64),
            ..mark(k * long)
        });
        stamps.read(&frame[..bytes * frame.len()]);
    }
    stamps.finish();
    let found = stamps.found();
    assert_eq!((found.blocks, found.unmatched_blocks), (3, 0));
    assert_eq!(
        (found.gaps, found.overlaps, found.stray_timestamps),
        (0, 0, 0)
    );
    assert_eq!(found.sound_ns, Some(3 * 32 * ms as i64));
}

/// The syncframes of the stream `name`.
fn syncframes(name: &str) -> Vec<Vec<u8>> {
    let stream = fixture(name);
    let (mut at, mut frames) = (0, Vec::new());
    while at < stream.len() {
        let long = oadec_eac3::FrameHeader::parse(&stream[at..]).unwrap();
        frames.push(stream[at..at + long.frame_bytes].to_vec());
        at += long.frame_bytes;
    }
    frames
}

/// `frames` with a block of `most` bytes at the most after another, each frame
/// beginning with one.
fn blocks_of(frames: &[Vec<u8>], most: usize) -> Timestamps {
    let mut stamps = Stamps::of_ac3();
    stamps.count_in(1_000_000);
    let (mut at, mut ns) = (0, 0);
    for frame in frames {
        for piece in frame.chunks(most) {
            stamps.mark(Mark {
                timestamp_ns: Some(ns),
                ..mark(at)
            });
            stamps.read(piece);
            at += piece.len() as u64;
        }
        ns += 32_000_000;
    }
    stamps.finish();
    stamps.found()
}

/// A syncframe is one unit in however many blocks it lies, and the last one is
/// told of at the end.
#[test]
fn a_syncframe_in_many_blocks_is_one_unit() {
    for name in [
        "authored-scene.ec3",
        "../../../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3",
    ] {
        let frames = &syncframes(name)[..8];
        let long: usize = frames.iter().map(Vec::len).sum();
        for most in [1, 2, 15, 16, 17, 40, 1000, usize::MAX] {
            let found = blocks_of(frames, most);
            assert_eq!(found.why_not, None, "{name}, {most}");
            assert_eq!(found.blocks, 8, "{name}, {most}");
            let pieces: usize = frames.iter().map(|of| of.len().div_ceil(most)).sum();
            assert_eq!(found.unmatched_blocks, pieces as u64 - 8, "{name}, {most}");
            assert_eq!(
                (found.gaps, found.overlaps, found.drift_ns),
                (0, 0, Some(0))
            );
            assert_eq!(found.sound_ns, Some(8 * 32_000_000), "{name}, {most}");
        }
        assert!(long > 1000);
    }
}

/// `frame` as one of another kind: the substream `id` of `stream_type`.
fn of_kind(frame: &[u8], stream_type: u8, id: u8) -> Vec<u8> {
    let mut frame = frame.to_vec();
    frame[2] = frame[2] & 7 | stream_type << 6 | id << 3;
    frame
}

/// What depends on a frame, and another programme, sounds with it.
#[test]
fn frames_that_sound_at_one_time_are_counted_once() {
    let frames = &syncframes("authored-scene.ec3")[..6];
    let units: Vec<Vec<u8>> = frames
        .iter()
        .map(|frame| [(0, 0), (1, 0), (0, 1)].map(|(kind, id)| of_kind(frame, kind, id)))
        .map(|unit| unit.concat())
        .collect();
    let found = blocks_of(&units, usize::MAX);
    assert_eq!((found.blocks, found.unmatched_blocks), (6, 0));
    assert_eq!(found.sound_ns, Some(6 * 32_000_000));
}

/// `blocks` with their timestamps in milliseconds, read to the end.
fn timed(blocks: &[(Option<i64>, &[u8])]) -> Timestamps {
    timed_in(Stamps::of_ac3(), blocks)
}

/// [`timed`], of a track whose units `stamps` follows.
fn timed_in(stamps: Stamps, blocks: &[(Option<i64>, &[u8])]) -> Timestamps {
    ticked(stamps, 1_000_000, blocks)
}

/// The same with a step of `tick_ns`, in which the timestamps count.
fn ticked(mut stamps: Stamps, tick_ns: i64, blocks: &[(Option<i64>, &[u8])]) -> Timestamps {
    stamps.count_in(tick_ns.unsigned_abs());
    let mut at = 0;
    for &(ticks, bytes) in blocks {
        stamps.mark(Mark {
            timestamp_ns: ticks.map(|ticks| ticks * tick_ns),
            ..mark(at)
        });
        stamps.read(bytes);
        at += bytes.len() as u64;
    }
    stamps.finish();
    stamps.found()
}

/// The gaps, each with the sound before it, and the overlaps, all in
/// milliseconds, where the timestamps were measured.
fn steps_of(found: &Timestamps) -> (Vec<(i64, i64)>, u64) {
    assert_eq!((found.why_not, found.stray_timestamps), (None, 0));
    let steps = found.steps.iter();
    let steps = steps.map(|step| (step.sound_ns / 1_000_000, step.length_ns / 1_000_000));
    (steps.collect(), found.overlaps)
}

/// The programme is the one the decoder takes, whatever comes before it: with
/// frames of another in front, the gap behind them is still told. A track
/// without it is not measured.
#[test]
fn the_programme_followed_is_the_one_that_is_decoded() {
    let frames = &syncframes("authored-scene.ec3")[..8];
    for wrong in 1..8 {
        let of_another: Vec<Vec<u8>> = frames[..2]
            .iter()
            .map(|frame| of_kind(frame, 0, wrong))
            .collect();
        let mut blocks: Vec<(Option<i64>, &[u8])> = Vec::new();
        for (k, frame) in of_another.iter().chain(&frames[2..]).enumerate() {
            let late = if k < 5 { 0 } else { 500 };
            blocks.push((Some(32 * k as i64 + late), frame));
        }
        let found = timed(&blocks);
        assert_eq!((found.blocks, found.unmatched_blocks), (6, 2));
        // what was to be there of the programme, and is of another
        assert_eq!(steps_of(&found), (vec![(0, 64), (96, 500)], 0));

        let found = timed(&blocks[..2]);
        assert_eq!(found.why_not, Some(Unmeasured::NoUnit), "{wrong}");
        assert_eq!((found.blocks, found.unmatched_blocks), (0, 2));
        assert_eq!((found.gaps, found.sound_ns), (0, None));
    }
}

/// Where the first block has no timestamp, the sound begins to be held against
/// them at the first block that has one, whatever that begins with.
#[test]
fn a_track_is_measured_from_its_first_timestamp() {
    let frames = &syncframes("authored-scene.ec3")[..6];
    let [a, b, c, d, ..] = frames else {
        unreachable!()
    };
    let junk = [0; 100].as_slice();
    // behind bytes that are none
    let found = timed(&[
        (None, junk),
        (Some(0), junk),
        (Some(500), a),
        (Some(532), b),
    ]);
    assert_eq!(steps_of(&found), (vec![(0, 500)], 0));
    assert_eq!((found.first_ns, found.drift_ns), (Some(0), Some(0)));
    // behind a frame, whose sound is before it, and one that is none for want
    // of a sync word behind it
    let two = [a.as_slice(), b].concat();
    let found = timed(&[
        (None, &two),
        (Some(64), junk),
        (Some(128), c),
        (Some(160), d),
    ]);
    assert_eq!(steps_of(&found), (vec![(32, 64)], 0));
    assert_eq!(found.drift_ns, Some(0));
    // right behind a frame, with a sync word that begins none
    let word = [&[0x0b, 0x77, 0xff, 0xff], junk].concat();
    let found = timed(&[(None, a), (Some(32), &word), (Some(96), b), (Some(128), c)]);
    assert_eq!(steps_of(&found), (vec![(32, 64)], 0));
    // a track that is whole but for that one timestamp
    let found = timed(&[(None, a), (Some(32), b), (Some(64), c), (Some(96), d)]);
    assert_eq!(steps_of(&found), (vec![], 0));
    assert_eq!(
        (found.first_ns, found.drift_ns),
        (Some(32_000_000), Some(0))
    );
}

/// A gap before the first unit is none of the steps of a clock that is off
/// behind it, whether there was sound before the first timestamp or not. Where
/// that is inside a frame, the first step behind it is one.
#[test]
fn a_gap_before_the_first_unit_is_no_drift() {
    let frames = &syncframes("authored-scene.ec3")[..40];
    let junk = [0; 100].as_slice();
    for steps in [7, 8] {
        let few = steps == 7;
        // 10 ms, and as much at each block behind the second
        let behind = (2..2 + steps).map(|k| 32 * k + 10 * k);
        let at = [10, 42].into_iter().chain(behind);
        let mut blocks: Vec<(Option<i64>, &[u8])> = vec![(Some(0), junk)];
        blocks.extend(at.zip(frames).map(|(ms, frame)| (Some(ms), &frame[..])));
        let (told, overlaps) = steps_of(&timed(&blocks));
        assert_eq!((told[0], overlaps), ((0, 10), 0));
        assert_eq!(told.len() as i64, if few { 1 + steps } else { 1 });
        // 13 ms behind nine frames and one that is none for want of a sync word
        // behind it, and a clock that is off by 4 %
        let mut blocks: Vec<(Option<i64>, &[u8])> = Vec::new();
        blocks.extend(frames[..10].iter().map(|frame| (None, &frame[..])));
        blocks.push((Some(320), junk));
        let at = (0..=3 * steps).map(|k| 333 + 32 * k * 25 / 24);
        blocks.extend(
            at.zip(&frames[10..])
                .map(|(ms, frame)| (Some(ms), &frame[..])),
        );
        let (told, overlaps) = steps_of(&timed(&blocks));
        assert_eq!((told[0], overlaps), ((288, 13), 0));
        assert_eq!(told.len() as i64, if few { 1 + steps } else { 1 });
        // no gap, the first timestamp inside a frame, and 2 ms at each
        let (half, rest) = frames[0].split_at(frames[0].len() / 2);
        let mut blocks: Vec<(Option<i64>, &[u8])> = vec![(None, half), (Some(0), rest)];
        let at = (1..=steps).map(|k| 34 * k);
        blocks.extend(
            at.zip(&frames[1..])
                .map(|(ms, frame)| (Some(ms), &frame[..])),
        );
        let (told, overlaps) = steps_of(&timed(&blocks));
        assert_eq!(
            (told.len() as i64, overlaps),
            (if few { steps } else { 0 }, 0)
        );
    }
}

/// A first timestamp inside a frame is that of the frame or of what is behind
/// it, as the file was written: neither is a gap or an overlap, and the gap
/// behind it is told.
#[test]
fn a_first_timestamp_inside_a_frame_makes_nothing_up() {
    let frames = &syncframes("authored-scene.ec3")[..4];
    let [a, b, c, d] = frames else { unreachable!() };
    let (half, rest) = a.split_at(a.len() / 2);
    let depends = of_kind(a, 1, 0);
    let rest_and_b = [rest, b].concat();
    for late in [0, 500] {
        let gap = |sound: i64| {
            if late == 0 {
                vec![]
            } else {
                vec![(sound, late)]
            }
        };
        // each part with the time of the frame, and so what depends on it
        for (one, other) in [(half, rest), (a, &depends)] {
            let found = timed(&[
                (None, one),
                (Some(0), other),
                (Some(32 + late), b),
                (Some(64 + late), c),
            ]);
            assert_eq!(steps_of(&found), (gap(32), 0));
            assert_eq!(found.drift_ns, Some(0));
        }
        // and where that is not the first of the track
        let found = timed(&[
            (None, d),
            (None, half),
            (Some(32), rest),
            (Some(64 + late), b),
            (Some(96 + late), c),
        ]);
        assert_eq!(steps_of(&found), (gap(64), 0));
        assert_eq!(found.drift_ns, Some(0));
        // that of the first frame that begins in the block
        let found = timed(&[
            (None, half),
            (Some(32), &rest_and_b),
            (Some(64), c),
            (Some(96 + late), d),
        ]);
        assert_eq!(steps_of(&found), (gap(96), 0));
        assert_eq!(found.drift_ns, Some(0));
    }
}

/// The same of a TrueHD track: what is missing between its first timestamp and
/// the first unit that begins with a block is a gap, and the first timestamp
/// makes nothing up where it is inside a unit.
#[test]
fn a_truehd_track_is_measured_from_its_first_timestamp() {
    let stream = first_of("authored-scene.mlp", 20_000);
    let mut extractor = Extractor::new();
    extractor.push(&stream);
    let units: Vec<Vec<u8>> = std::iter::from_fn(|| extractor.next_unit().unwrap())
        .map(|unit| unit.bytes)
        .collect();
    // 5 ms each, of which the first begins with a major sync
    let of: Vec<Vec<u8>> = units
        .as_chunks::<6>()
        .0
        .iter()
        .map(|six| six.concat())
        .collect();
    let [a, b, c, d] = [0, 1, 2, 3].map(|k| of[k].as_slice());
    let timed = |blocks: &[_]| timed_in(Stamps::of_truehd(), blocks);
    let junk = [0; 100].as_slice();
    // behind bytes that are none
    let found = timed(&[
        (None, junk),
        (Some(0), junk),
        (Some(500), a),
        (Some(505), b),
    ]);
    assert_eq!(steps_of(&found), (vec![(0, 500)], 0));
    assert_eq!((found.first_ns, found.drift_ns), (Some(0), Some(0)));
    // in the block of the first unit
    let first = [junk, a].concat();
    let found = timed(&[(Some(0), &first), (Some(505), b), (Some(510), c)]);
    assert_eq!(steps_of(&found), (vec![(5, 500)], 0));
    // units without a major sync before them, which no decoder can begin with
    let found = timed(&[(Some(0), b), (Some(5), c), (Some(10), a), (Some(15), b)]);
    assert_eq!(steps_of(&found), (vec![(0, 10)], 0));
    // behind units, whose sound is before it
    let found = timed(&[(None, a), (Some(5), junk), (Some(100), a), (Some(105), b)]);
    assert_eq!(steps_of(&found), (vec![(5, 95)], 0));
    // a track that is whole but for that one timestamp
    let found = timed(&[(None, a), (Some(5), b), (Some(10), c), (Some(15), d)]);
    assert_eq!(steps_of(&found), (vec![], 0));
    assert_eq!((found.first_ns, found.drift_ns), (Some(5_000_000), Some(0)));
    // inside a unit, as the time of that or of the next
    let (half, rest) = b.split_at(units[6].len() / 2);
    let begun = [a, half].concat();
    for late in [0, 500] {
        for first in [5, 6] {
            let found = timed(&[
                (None, &begun),
                (Some(first), rest),
                (Some(10 + late), c),
                (Some(15 + late), d),
            ]);
            let gap = if late == 0 { vec![] } else { vec![(10, late)] };
            let (steps, overlaps) = steps_of(&found);
            assert_eq!((steps.len(), overlaps), (gap.len(), 0), "{first}");
            for (step, want) in steps.iter().zip(&gap) {
                assert!(step.0 == want.0 && (step.1 - want.1).abs() <= 1, "{step:?}");
            }
        }
    }
    // and where the timestamps are finer than a unit is long
    let fine = |blocks: &[_]| ticked(Stamps::of_truehd(), 100_000, blocks);
    for first in [50, 58] {
        let found = fine(&[
            (None, &begun),
            (Some(first), rest),
            (Some(100), c),
            (Some(150), d),
        ]);
        assert_eq!(steps_of(&found), (vec![], 0), "{first}");
    }
    let first = [junk, a].concat();
    let found = fine(&[(Some(0), &first), (Some(45), b), (Some(95), c)]);
    assert_eq!(steps_of(&found), (vec![(5, 0)], 1));
    assert_eq!(found.overlaps_ns, 500_000);
}

/// The header of an E-AC-3 syncframe of two channels, six blocks and `bytes`
/// bytes.
fn header(bytes: usize) -> [u8; 8] {
    let words = (bytes / 2 - 1).to_be_bytes();
    let [.., high, low] = words;
    [0x0b, 0x77, high, low, 0x34, 0x80, 0, 0]
}

/// The syncframes the decoder is given of `stream`: where each begins, and the
/// samples in all that follow in time.
fn decoded(stream: &[u8]) -> (Vec<u64>, u64) {
    let source = crate::source::Source::memory("a stream", stream.to_vec());
    let (mut places, mut samples) = (Vec::new(), 0);
    crate::eac3::for_each_frame(&source, |offset, _, header| {
        assert_eq!((header.sample_rate, header.substream_id), (48_000, 0));
        places.push(offset);
        samples += header.samples() as u64;
        Ok(())
    })
    .unwrap();
    (places, samples)
}

/// `stream` in reads of the lengths `most` gives, with a block at each of
/// `places`.
fn followed_ac3(stream: &[u8], places: &[u64], mut most: impl FnMut() -> usize) -> Stamps {
    let mut stamps = Stamps::of_ac3();
    let (mut at, mut next) = (0, places.iter().map(|&at| at as usize).peekable());
    while at < stream.len() {
        if next.next_if_eq(&at).is_some() {
            stamps.mark(mark(at as u64));
        }
        let end = next.peek().copied().unwrap_or(stream.len());
        let read = most().min(end - at);
        stamps.read(&stream[at..at + read]);
        at += read;
    }
    stamps.finish();
    stamps
}

/// Of a stream that is damaged in whatever way the frames that are counted are
/// the ones the decoder is given, every one of them and no other, in whatever
/// pieces the stream comes.
#[test]
fn the_syncframes_followed_are_those_of_the_decoder() {
    let real = syncframes("authored-scene.ec3");
    let mut draws = Draws(0x51_7cc1_b727_220a);
    let (mut all, mut lost) = (0, 0);
    for round in 0..600 {
        // the frames of a stream, or frames of other lengths, most of which
        // are whole multiples of 16 bytes as those of real streams are
        let mut stream = if round % 2 == 0 {
            real[..12].concat()
        } else {
            let long = 16 * (4 + draws.below(200)) + 2 * (draws.below(4) / 3);
            let frame = |k: usize| {
                let mut frame = vec![(k * 7) as u8 | 0x80; long];
                frame[..8].copy_from_slice(&header(long));
                frame
            };
            (0..12).flat_map(frame).collect()
        };
        for _ in 0..1 + draws.below(4) {
            let at = draws.below(3) / 2 * draws.below(stream.len());
            match draws.below(6) {
                0 => stream[at] ^= 1 << draws.below(8),
                1 => drop(stream.drain(at..(at + 1 + draws.below(900)).min(stream.len()))),
                2 => drop(stream.splice(at..at, vec![0x0b; 1 + draws.below(200)])),
                3 => drop(stream.splice(at..at, [0x0b, 0x77])),
                4 => drop(stream.splice(at..at, vec![0; 1 + draws.below(64)])),
                _ => {
                    let long = [4094, 4096][draws.below(2)];
                    drop(stream.splice(at..at, header(long)));
                }
            }
        }
        stream.truncate(stream.len() - draws.below(400).min(stream.len() - 1));
        let (places, samples) = decoded(&stream);
        for most in [1, 15, 16, 17, 4096, 0] {
            let what = format!("stream {round}, pieces of {most}");
            let stamps = followed_ac3(&stream, &places, || match most {
                0 => 1 + draws.below(3000),
                most => most,
            });
            let found = &stamps.line.found;
            assert_eq!(
                (found.blocks, found.unmatched_blocks, found.why_not),
                (places.len() as u64, 0, None),
                "{what}"
            );
            let ns = samples * 1_000_000_000 / 48_000;
            assert_eq!(stamps.line.sound.ns(), ns as i64, "{what}");
        }
        all += places.len();
        lost += usize::from(places.len() < 12);
    }
    assert!(all > 4000 && lost > 200, "{all} {lost}");
}

/// Bytes that are no stream are held up to a limit and are looked through once
/// or a few times, however small the blocks they come in; the blocks in them do
/// not wait, and the frames behind them are found.
#[test]
fn what_is_no_syncframe_is_not_held_for_ever() {
    let frames = syncframes("authored-scene.ec3");
    let mut stamps = Stamps::of_ac3();
    let (mut at, mut held, mut looks) = (0, 0, 0);
    let mut block = |stamps: &mut Stamps, bytes: &[u8]| {
        stamps.mark(mark(at));
        stamps.read(bytes);
        at += bytes.len() as u64;
        let Units::Ac3(units) = &stamps.units else {
            unreachable!()
        };
        held = held.max(units.splitter.held());
        looks += usize::from(units.unread == Some(0));
    };
    for _ in 0..9 << 14 {
        // the first half of a sync word, and no second one
        block(&mut stamps, &[[0; 63].as_slice(), &[0x0b]].concat());
    }
    for frame in &frames[..4] {
        block(&mut stamps, frame);
    }
    stamps.finish();
    assert!(held < 5 << 20, "{held}");
    // the first block, and then each half of a mebibyte that is full behind it
    assert_eq!(looks, 18);
    let found = stamps.found();
    assert_eq!(found.why_not, None);
    assert_eq!((found.blocks, found.unmatched_blocks), (4, 9 << 14));
    assert_eq!(found.sound_ns, Some(4 * 32_000_000));
}

/// Nor is more held where the bytes come in the pieces a file is read in. In
/// those of a byte less, the splitter is asked once just before the end of its
/// window, and then not before most of another piece is there too.
#[test]
fn the_pieces_a_file_is_read_in_are_within_the_limit() {
    let piece = vec![0; 64 << 10];
    for short in [0, 1, 16, 5000] {
        let bytes = &piece[short..];
        let mut stamps = Stamps::of_ac3();
        stamps.mark(mark(0));
        let mut most = 0;
        for _ in 0..24 << 4 {
            stamps.read(bytes);
            let Units::Ac3(units) = &stamps.units else {
                unreachable!()
            };
            most = most.max(units.splitter.held());
        }
        assert!((4 << 20..5 << 20).contains(&most), "{short}: {most}");
    }
}

/// A syncframe behind bytes that are none is told of as soon as it is there,
/// also where each sync word lies in two blocks.
#[test]
fn a_syncframe_behind_other_bytes_is_told_of_at_once() {
    // the first frame has the two bytes of a sync word inside it as well
    let frames = syncframes("authored-scene.ec3")[1..5].concat();
    let long = frames.len() / 4;
    let words = frames.windows(2).filter(|pair| *pair == [0x0b, 0x77]);
    assert_eq!(words.count(), 4);
    for early in [0, 1] {
        let stream = [&[0; 640], &frames[..]].concat();
        let mut stamps = Stamps::of_ac3();
        let mut told = Vec::new();
        let mut from = 0;
        for k in 0..=4 {
            let to = (640 + k * long + early).min(stream.len());
            stamps.mark(mark(from as u64));
            stamps.read(&stream[from..to]);
            told.push(stamps.line.sound.ns() / 32_000_000);
            from = to;
        }
        // each once the 4096 bytes are there that the decoder goes on with
        assert_eq!(told, [0, 0, 0, 1, 2], "{early}");
    }
}

/// A sync word that lies in two blocks begins none of the second, and one byte
/// that could begin one waits for the next.
#[test]
fn a_block_that_does_not_begin_like_a_syncframe_does_not_wait() {
    let frame = &syncframes("authored-scene.ec3")[0];
    let mut stamps = Stamps::of_ac3();
    let (mut at, mut waiting) = (0, Vec::new());
    let long = header(4096);
    for bytes in [
        &long[..],
        &[0x0b],
        &[0x0b],
        &[0x77],
        &[0x0b, 1],
        &[0x0b, 0x77],
        &[5],
    ] {
        stamps.mark(mark(at));
        stamps.read(bytes);
        at += bytes.len() as u64;
        waiting.push(stamps.line.marks.len());
    }
    assert_eq!(waiting, [1, 2, 2, 2, 2, 3, 3]);
    assert_eq!(stamps.line.found.unmatched_blocks, 4);
    for _ in 0..3 {
        stamps.mark(mark(at));
        stamps.read(frame);
        at += frame.len() as u64;
    }
    stamps.finish();
    let found = stamps.found();
    assert_eq!((found.blocks, found.unmatched_blocks), (3, 7));
}

/// Behind a header that is wrong and asks for the longest frame there is, all
/// that begin like one wait. Where they are more than can, it is said that
/// nothing was measured.
#[test]
fn as_many_blocks_wait_as_the_longest_syncframe_can_hide() {
    let frames = &syncframes("authored-scene.ec3")[..3];
    // the first and a frame lie in what is asked for with them; what they
    // begin is of a type there is none of
    for (blocks, waits) in [(1022, true), (1023, false)] {
        let mut stamps = Stamps::of_ac3();
        let mut at = 0;
        let long = header(4096);
        let few = vec![[0x0b, 0x77, 0xff].as_slice(); blocks];
        let sound = frames.iter().map(Vec::as_slice);
        for bytes in [&long[..]].into_iter().chain(few).chain(sound) {
            stamps.mark(mark(at));
            stamps.read(bytes);
            at += bytes.len() as u64;
        }
        stamps.finish();
        let found = stamps.found();
        assert_eq!(found.why_not.is_none(), waits, "{blocks}: {found:?}");
        assert_eq!(
            (found.blocks, found.unmatched_blocks),
            (3, blocks as u64 + 1)
        );
        if !waits {
            assert_eq!(found.why_not, Some(Unmeasured::Waiting));
            assert_eq!(found.sound_ns, None);
        }
    }
}

/// The time of the samples is worked out from all of them, and does not add
/// up what is lost in rounding one unit.
#[test]
fn the_length_of_the_sound_is_rounded_once() {
    let mut sound = Sound::default();
    for _ in 0..44_100 {
        sound.add(40, 44_100);
    }
    assert_eq!(sound.ns(), 40_000_000_000);
    sound.add(48_000, 48_000);
    sound.add(24_000, 48_000);
    assert_eq!(sound.ns(), 41_500_000_000);
    // part of a second at the one rate, and then the other
    let mut sound = Sound::default();
    sound.add(40, 44_100);
    sound.add(40, 48_000);
    assert_eq!(sound.ns(), 907_029 + 833_333);
    // the highest rate there is a number for, a sample short of a second
    let mut sound = Sound::default();
    sound.add(u64::from(u32::MAX) - 1, u32::MAX);
    assert_eq!(sound.ns(), 999_999_999);
}

/// Between two steps there is a tick of rounding, and so many of them are no
/// drift.
#[test]
fn every_stretch_between_two_steps_may_be_off_by_a_tick() {
    for (gaps, overlaps, ns, drifts) in [
        (0, 0, 1000, false),
        (0, 0, 1001, true),
        (0, 0, -1001, true),
        (2, 1, -4000, false),
        (2, 1, 4001, true),
    ] {
        let found = Timestamps {
            tick_ns: 1000,
            gaps,
            overlaps,
            drift_ns: Some(ns),
            ..Timestamps::of("units")
        };
        assert_eq!(found.drifts(), drifts, "{gaps} {overlaps} {ns}");
    }
}
