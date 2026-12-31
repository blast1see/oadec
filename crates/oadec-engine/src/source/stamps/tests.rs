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

/// What depends on a frame, and another programme, sounds with it.
#[test]
fn frames_that_sound_at_one_time_are_counted_once() {
    let of = |frame: &Vec<u8>, stream_type: u8, id: u8| {
        let mut frame = frame.clone();
        frame[2] = frame[2] & 7 | stream_type << 6 | id << 3;
        frame
    };
    let frames = &syncframes("authored-scene.ec3")[..6];
    // the programme the stream begins with, whichever that is
    for (first, other) in [(0, 1), (3, 0)] {
        let units: Vec<Vec<u8>> = frames
            .iter()
            .map(|frame| [of(frame, 0, first), of(frame, 1, 0), of(frame, 0, other)].concat())
            .collect();
        let found = blocks_of(&units, usize::MAX);
        assert_eq!((found.blocks, found.unmatched_blocks), (6, 0));
        assert_eq!(found.sound_ns, Some(6 * 32_000_000));
    }
}

/// Of a damaged stream every frame that is counted is one the decoder finds,
/// and it finds few that are not: where the stream was lost.
#[test]
fn the_syncframes_followed_are_those_of_the_decoder() {
    let frames = syncframes("authored-scene.ec3");
    let mut draws = Draws(0x51_7cc1_b727_220a);
    let (mut all, mut missed) = (0, 0);
    for round in 0..300 {
        let mut stream = frames[..12].concat();
        for _ in 0..draws.below(4) {
            let at = draws.below(stream.len());
            match draws.below(4) {
                0 => stream[at] ^= 1 << draws.below(8),
                1 => drop(stream.drain(at..(at + 1 + draws.below(900)).min(stream.len()))),
                2 => drop(stream.splice(at..at, vec![0x0b; 1 + draws.below(200)])),
                _ => drop(stream.splice(at..at, [0x0b, 0x77])),
            }
        }
        stream.truncate(stream.len() - draws.below(400));
        let mut decoder = Splitter::new(1 << 20);
        decoder.push(&stream);
        decoder.finish();
        let mut places = Vec::new();
        loop {
            match decoder.next() {
                Split::Frame { offset, .. } => places.push(offset),
                Split::End => break,
                _ => {}
            }
        }
        // a block at every byte says where a frame was found
        let mut stamps = Stamps::of_ac3();
        for (at, byte) in stream.iter().enumerate() {
            if places.contains(&(at as u64)) {
                stamps.mark(mark(at as u64));
            }
            stamps.read(&[*byte]);
        }
        stamps.finish();
        let (blocks, sound) = (stamps.line.found.blocks, stamps.line.sound.ns());
        assert_eq!(sound, blocks as i64 * 32_000_000, "stream {round}");
        all += places.len() as u64;
        missed += places.len() as u64 - blocks;
    }
    assert!(all > 2000 && missed * 100 < all, "{missed} of {all}");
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
