//! The units followed here are the ones the decoder is given, however the
//! stream is damaged and cut into reads.

use std::path::Path;

use oadec_truehd::Extractor;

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

/// `stream` in reads of random sizes, with a block at each of `places`.
fn followed(stream: &[u8], places: &[u64], draws: &mut Draws) -> Timestamps {
    let mut stamps = Stamps::of_truehd();
    let mut at = 0;
    let ends = places.iter().map(|&k| k as usize).chain([stream.len()]);
    for (k, end) in ends.enumerate() {
        while at < end {
            let most = [3, 90, 5000][draws.below(3)];
            let n = (1 + draws.below(most)).min(end - at);
            stamps.read(&stream[at..at + n]);
            at += n;
        }
        if k < places.len() {
            stamps.mark(mark(places[k]));
        }
    }
    stamps.found()
}

/// Every unit the decoder takes from `stream` is met where it begins, and no
/// other: a stamp at each is matched, and the sound is that of so many units.
/// How often it was lost, and how often a major sync was none.
fn agrees(stream: &[u8], samples: u64, rate: u64, draws: &mut Draws, what: &str) -> [u64; 2] {
    let mut extractor = Extractor::new();
    extractor.push(stream);
    let mut places = Vec::new();
    while let Some(unit) = extractor.next_unit().unwrap() {
        places.push(unit.offset);
    }
    let found = followed(stream, &places, draws);
    let units = places.len() as u64;
    assert_eq!((found.blocks, found.unmatched), (units, 0), "{what}");
    let ns = units * samples * 1_000_000_000 / rate;
    assert_eq!(found.sound_ns, ns as i64, "{what}");
    let stats = &extractor.stats;
    [
        stats.resyncs,
        stats.major_sync_crc_failures + stats.foreign_syncs,
    ]
}

#[test]
fn the_units_followed_are_the_units_of_the_decoder() {
    let mut draws = Draws(0x9e37_79b9_7f4a_7c15);
    let (mut lost, mut hurt) = (0, 0);
    for (name, samples, rate) in [
        ("truehd-20-44k.thd", 40, 44_100),
        ("truehd-51-88k.thd", 80, 88_200),
        ("mlp-51-96k.mlp", 80, 96_000),
        ("truehd-20-192k.thd", 160, 192_000),
    ] {
        let whole = fixture(name);
        for round in 0..60 {
            let mut stream = whole.repeat(2);
            for _ in 0..round.min(12) {
                // the end is left whole: what a cut last unit is, only the
                // end of the stream tells
                let at = draws.below(whole.len());
                match draws.below(3) {
                    0 => stream[at] ^= 1 << draws.below(8),
                    1 => drop(stream.drain(at..at + 1 + draws.below(300))),
                    _ => {
                        let sync = &whole[4..8];
                        stream.splice(at..at, sync.iter().copied());
                    }
                }
            }
            let what = format!("{name} {round}");
            let [of_these, wrong] = agrees(&stream, samples, rate, &mut draws, &what);
            lost += of_these;
            hurt += wrong;
        }
    }
    assert!(lost > 200 && hurt > 20, "{lost} {hurt}");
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
        let [lost, _] = agrees(&stream, 40, 44_100, &mut draws, &what);
        assert!(lost > 0, "{what}");
    }
}

/// Of two blocks at one place the first has no byte, and so no sound: the
/// unit there is the second one's.
#[test]
fn a_block_without_a_byte_gives_way_to_the_next() {
    let ms = 1_000_000;
    let mut stamps = Stamps::of_frames(Some(ms));
    stamps.count_in(ms);
    for (at, timestamp_ms, bytes) in [(0, 0, 1), (1, 9, 0), (1, 1, 1), (2, 2, 1)] {
        stamps.mark(Mark {
            timestamp_ns: Some(timestamp_ms * ms as i64),
            ..mark(at)
        });
        stamps.read(&[7][..bytes]);
    }
    let found = stamps.found();
    assert_eq!((found.blocks, found.unmatched), (3, 0));
    assert_eq!((found.gaps, found.overlaps, found.stray), (0, 0, 0));
    assert_eq!(found.sound_ns, 3 * ms as i64);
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
            ..Timestamps::default()
        };
        assert_eq!(found.drifts(), drifts, "{gaps} {overlaps} {ns}");
    }
}
