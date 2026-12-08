//! Round 11: `timing.gap`, a timing jump at which both clocks of a TrueHD
//! stream move on, the input one by more than 75 ms, so that the timeline
//! the stream codes has samples in it no access unit fills.
//!
//! The streams are written by `oadec-synth` and cut at their access units:
//! the units between two major syncs are left out, which moves both clocks
//! on by the time those units took and keeps the advance, a valid seamless
//! branch with a gap of exactly that many samples. Nothing is a real stream.

use oadec_engine::api::Source;
use oadec_engine::scan;
use oadec_synth::recipe::Made;
use oadec_synth::signal::noise;
use oadec_synth::{Coding, Family, Layout, UnitPlan};
use oadec_truehd::{AccessUnit, RuleId, Severity};

/// Samples in an access unit of the recipe (48 kHz).
const SPA: u64 = 40;

/// Access units of the stream: 200 ms of it at 40 samples a unit.
const UNITS: usize = 240;

/// The access units of a stream of two channels of noise, a major sync
/// every eight units (the writer's default).
fn plain() -> Vec<Vec<u8>> {
    let layout = Layout::new(Family::TrueHd, 48_000, 2);
    let n = UNITS * SPA as usize;
    let made = Made {
        plans: vec![
            UnitPlan::uniform(&[SPA as usize], &[Coding::default(), Coding::default()]);
            UNITS
        ],
        pcm: vec![noise(n, 16, 1), noise(n, 16, 2)],
        layout,
    };
    let stream = made.stream().expect("written");
    let ends = stream
        .unit_offsets
        .iter()
        .skip(1)
        .copied()
        .chain([stream.bytes.len()]);
    stream
        .unit_offsets
        .iter()
        .zip(ends)
        .map(|(&start, end)| stream.bytes[start..end].to_vec())
        .collect()
}

/// The first unit at or after `from` that carries a major sync.
fn sync_at_or_after(units: &[Vec<u8>], from: usize) -> usize {
    (from..units.len())
        .find(|&k| {
            AccessUnit::parse(&units[k], None)
                .ok()
                .and_then(|(au, _)| au.major_sync)
                .is_some()
        })
        .expect("a major sync")
}

/// The first `keep` units, then the stream again from its first major sync
/// at or after unit `from`: both clocks move on by the units left out.
fn cut(units: &[Vec<u8>], keep: usize, from: usize) -> (Vec<u8>, usize) {
    let at = sync_at_or_after(units, from);
    let mut bytes = units[..keep].concat();
    for u in &units[at..] {
        bytes.extend_from_slice(u);
    }
    (bytes, at)
}

/// Units left out past 75 ms: a gap, at the unit of the join, of exactly the
/// samples they took; the branch is valid, so the verdict is the stream's
/// without it (clean) and `--fail-on warning` fails it.
#[test]
fn units_left_out_past_75_ms_are_a_gap() {
    let units = plain();
    let keep = 3;
    let (bytes, at) = cut(&units, keep, 100);
    assert!(units.len() > at + 8, "the recipe is long enough");
    let gap = (at - keep) as u64 * SPA;
    assert!(gap > 3600, "more than 75 ms at 48 kHz");
    let scan = scan::scan_with(&Source::memory("cut", bytes), 20).expect("scanned");
    let t = &scan.timing_stats;
    assert_eq!((t.valid_branches, t.invalid_branches), (1, 0), "{t:?}");
    let named = scan
        .diag
        .tally
        .get(RuleId::TimingGap)
        .expect("the gap is named");
    assert_eq!(named.count, 1);
    assert_eq!(named.magnitude, gap);
    assert_eq!(named.first.at.unit, Some(keep as u64));
    assert!(
        named.first.message.contains(&format!("{gap} samples")),
        "{}",
        named.first.message
    );
    assert!(named.first.message.contains("seamless branch"));
    assert!(
        scan.diag.tally.passes(Severity::Error),
        "a warning by default"
    );
    assert!(!scan.diag.tally.passes(Severity::Warning));
}

/// Units left out within 75 ms move both clocks on as well, and the input
/// one by no more than 75 ms: no gap is named.
#[test]
fn units_left_out_within_75_ms_are_no_gap() {
    let units = plain();
    let keep = sync_at_or_after(&units, 8);
    let (bytes, at) = cut(&units, keep, keep + 1);
    assert!((at - keep) as u64 * SPA <= 3600, "{keep} {at}");
    let scan = scan::scan_with(&Source::memory("cut", bytes), 20).expect("scanned");
    assert!(scan.diag.tally.get(RuleId::TimingGap).is_none());
}

/// A stream laid twice end to end: both clocks go back, a valid branch and
/// no gap.
#[test]
fn clocks_that_go_back_are_no_gap() {
    let units = plain();
    let bytes = [units.concat(), units.concat()].concat();
    let scan = scan::scan_with(&Source::memory("twice", bytes), 20).expect("scanned");
    assert_eq!(scan.timing_stats.valid_branches, 1);
    assert!(scan.diag.tally.get(RuleId::TimingGap).is_none());
}
