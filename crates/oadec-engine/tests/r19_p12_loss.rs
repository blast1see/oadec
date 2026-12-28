//! Round 19: where access units are lost from the middle of a TrueHD restart
//! interval, and what the decode makes of the sound after them.
//!
//! The streams are written by `oadec-synth` and cut at their access units.

use oadec_synth::recipe::Made;
use oadec_synth::signal::noise;
use oadec_synth::{Coding, Family, Layout, UnitPlan};
use oadec_truehd::{AccessUnit, Decoder, StreamConfig};

/// Samples in an access unit of the recipe (48 kHz).
const SPA: usize = 40;

/// The access units of a stream of two channels of noise.
fn units_of(units: usize) -> Vec<Vec<u8>> {
    let layout = Layout::new(Family::TrueHd, 48_000, 2);
    let n = units * SPA;
    let made = Made {
        plans: vec![UnitPlan::uniform(&[SPA], &[Coding::default(), Coding::default()]); units],
        pcm: vec![noise(n, 16, 1), noise(n, 16, 2)],
        layout,
    };
    let stream = made.stream().expect("written");
    let ends = stream.unit_offsets.iter().skip(1).copied();
    let ends = ends.chain([stream.bytes.len()]);
    let starts = stream.unit_offsets.iter().copied();
    starts
        .zip(ends)
        .map(|(start, end)| stream.bytes[start..end].to_vec())
        .collect()
}

/// Which units have a restart header.
fn restarts(units: &[Vec<u8>]) -> Vec<bool> {
    let mut config: Option<StreamConfig> = None;
    let read = |unit: &Vec<u8>| {
        let (au, now) = AccessUnit::parse(unit, config.as_ref()).expect("a unit");
        config = Some(now);
        au.directory.iter().any(|e| !e.restart_nonexistent)
    };
    units.iter().map(read).collect()
}

/// What the decoder says of each unit: units are missing right before it, and
/// its samples rest on units that are missing.
fn told(units: &[Vec<u8>]) -> Vec<(bool, bool)> {
    let (au, _) = AccessUnit::parse(&units[0], None).expect("the first unit");
    let mut decoder = Decoder::new(&au.major_sync.expect("a major sync"), 0).expect("a decoder");
    let say = |unit: &Vec<u8>| {
        let (out, _) = decoder.decode_concealing(unit).expect("decoded");
        (out.lost_before, out.suspect)
    };
    units.iter().map(say).collect()
}

#[test]
fn a_loss_is_found_at_the_first_unit_after_it_and_lasts_to_the_next_restart() {
    let units = units_of(240);
    let restart = restarts(&units);
    assert!(told(&units).iter().all(|t| *t == (false, false)));
    for at in 9..200 {
        for lost in [1, 2, 5] {
            let left = [&units[..at], &units[at + lost..]].concat();
            let header = &restart[at + lost..];
            let to = header.iter().position(|r| *r).unwrap();
            let inside = to > 0;
            for (k, told) in told(&left).into_iter().enumerate() {
                let want = (inside && k == at, (at..at + to).contains(&k));
                assert_eq!(told, want, "unit {k}, {lost} lost before {at}");
            }
        }
    }
}
