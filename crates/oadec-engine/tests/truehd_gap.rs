//! Round 11: `timing.gap`, a timing jump at which both clocks of a TrueHD
//! stream move on, the input one by more than 75 ms, so that the timeline
//! the stream codes has samples in it no access unit fills.
//!
//! The streams are written by `oadec-synth` and cut at their access units:
//! the units between two major syncs are left out, which moves both clocks
//! on by the time those units took and keeps the advance, a valid seamless
//! branch with a gap of exactly that many samples. A valid branch is not
//! asked for a gap (review B1): two 16-bit clocks that go back together read
//! as two that move on, and a stream laid after a part of itself does that.
//! Where the input timing after the cut is moved back as well, the advance
//! jumps and the branch is invalid, the shape of a jump a gap is named at.
//! Nothing is a real stream but the repository's fixture.

use oadec_engine::api::Source;
use oadec_engine::scan;
use oadec_synth::recipe::Made;
use oadec_synth::signal::noise;
use oadec_synth::{Coding, Family, Layout, UnitPlan};
use oadec_truehd::{AccessUnit, Repairer, RuleId, Severity};

/// Samples in an access unit of the recipe (48 kHz).
const SPA: u64 = 40;

/// Access units of the stream: 200 ms of it at 40 samples a unit.
const UNITS: usize = 240;

/// The access units of a stream of two channels of noise, `units` of them,
/// a major sync every eight units (the writer's default).
fn plain_of(units: usize) -> Vec<Vec<u8>> {
    let layout = Layout::new(Family::TrueHd, 48_000, 2);
    let n = units * SPA as usize;
    let made = Made {
        plans: vec![
            UnitPlan::uniform(&[SPA as usize], &[Coding::default(), Coding::default()]);
            units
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

/// The access units of a 200 ms stream ([`plain_of`]).
fn plain() -> Vec<Vec<u8>> {
    plain_of(UNITS)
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

/// Units left out past 75 ms keep the advance: a valid branch, whose two
/// clocks read as moving on by the samples the units took, and read the
/// same had both gone back `65536` less that many together. No gap is
/// named; the verdict is the stream's without it, under every severity.
#[test]
fn units_left_out_past_75_ms_at_a_valid_branch_are_no_gap() {
    let units = plain();
    let (bytes, at) = cut(&units, 3, 100);
    assert!((at - 3) as u64 * SPA > 3600, "more than 75 ms at 48 kHz");
    let scan = scan::scan_with(&Source::memory("cut", bytes), 20).expect("scanned");
    let t = &scan.timing_stats;
    assert_eq!((t.valid_branches, t.invalid_branches), (1, 0), "{t:?}");
    assert!(scan.diag.tally.get(RuleId::TimingGap).is_none());
    assert!(scan.diag.tally.passes(Severity::Warning));
}

/// `units` with the input timing of every unit from `from` on moved back
/// `by` samples, the check nibble of each made right again (the repairer
/// reads every unit, as it reads a stream; the units before `from` it leaves
/// as they were).
fn input_back(units: &[Vec<u8>], from: usize, by: u16) -> Vec<u8> {
    let mut repair = Repairer::new();
    let mut bytes = Vec::new();
    for (k, u) in units.iter().enumerate() {
        let mut u = u.clone();
        if k >= from {
            let t = u16::from_be_bytes([u[2], u[3]]).wrapping_sub(by);
            u[2..4].copy_from_slice(&t.to_be_bytes());
        }
        let done = repair.repair(&mut u);
        assert!(k >= from || !done.any(), "unit {k}: {done:?}");
        bytes.extend_from_slice(&u);
    }
    bytes
}

/// Units left out past 75 ms where the input timing from the join on comes
/// 200 samples early as well: the advance jumps by 200, more than three
/// quarters of a unit, so the branch is invalid, and both clocks move on,
/// the output one by the samples the units took. That is the gap, named at
/// the unit of the join beside the invalid branch, a warning of its own.
#[test]
fn units_left_out_at_a_jump_that_is_not_valid_are_a_gap() {
    let units = plain();
    let keep = 3;
    let at = sync_at_or_after(&units, 100);
    assert!(units.len() > at + 8, "the recipe is long enough");
    let joined: Vec<Vec<u8>> = units[..keep].iter().chain(&units[at..]).cloned().collect();
    let bytes = input_back(&joined, keep, 200);
    let gap = (at - keep) as u64 * SPA;
    assert!(
        gap + SPA - 200 > 3600,
        "the input clock moves on past 75 ms"
    );
    let scan = scan::scan_with(&Source::memory("cut", bytes), 20).expect("scanned");
    let t = &scan.timing_stats;
    assert_eq!((t.valid_branches, t.invalid_branches), (0, 1), "{t:?}");
    let named = scan
        .diag
        .tally
        .get(RuleId::TimingGap)
        .expect("the gap is named");
    assert_eq!(named.count, 1);
    assert_eq!(named.magnitude, gap);
    assert_eq!(named.first.at.unit, Some(keep as u64));
    assert!(
        named.first.message.starts_with(&format!(
            "a gap of {gap} samples ({:.1} ms), or the clocks went back {} samples (",
            gap as f64 / 48.0,
            65_536 - gap
        )),
        "{}",
        named.first.message
    );
    assert_eq!(
        scan.diag
            .tally
            .get(RuleId::TimingInvalidBranch)
            .map(|r| r.count),
        Some(1)
    );
}

/// A stream laid after a part of itself, both clocks going back about
/// 40 000 samples together, with the input timing of the second part moved
/// back 200 more, as in the jump above: the branch is invalid, and its 16
/// bits read as both clocks moving on the rest of their range. The rule
/// names that reading as it names a gap, and the message gives the other
/// beside it, for the stream does not tell them apart (review R1 of the
/// second review).
#[test]
fn clocks_that_go_back_at_a_jump_that_is_not_valid_read_both_ways() {
    let units = plain_of(1300);
    let from = sync_at_or_after(&units, 250);
    let keep = 1250;
    let joined: Vec<Vec<u8>> = units[..keep]
        .iter()
        .chain(&units[from..])
        .cloned()
        .collect();
    let bytes = input_back(&joined, keep, 200);
    let back = (keep - from) as u64 * SPA;
    let scan = scan::scan_with(&Source::memory("back", bytes), 20).expect("scanned");
    let t = &scan.timing_stats;
    assert_eq!((t.valid_branches, t.invalid_branches), (0, 1), "{t:?}");
    let named = scan
        .diag
        .tally
        .get(RuleId::TimingGap)
        .expect("the reading forward is named");
    assert_eq!(named.magnitude, 65_536 - back);
    assert!(
        named.first.message.ends_with(&format!(
            ", or the clocks went back {back} samples ({:.1} ms)",
            back as f64 / 48.0
        )),
        "{}",
        named.first.message
    );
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

/// A stream laid after a part of itself a second or so long: both clocks go
/// back 40 000 and 50 000 samples (0.83 s, 1.04 s), which 16 bits read as
/// 25 536 and 15 536 on, each clock moving on past 75 ms and by less than
/// half its period. The branch is valid and no gap is named.
#[test]
fn clocks_that_go_back_a_second_are_no_gap() {
    let units = plain_of(1300);
    for back in [1000, 1250] {
        let bytes = [units[..back].concat(), units.concat()].concat();
        let scan = scan::scan_with(&Source::memory("back", bytes), 20).expect("scanned");
        let t = &scan.timing_stats;
        assert_eq!(
            (t.valid_branches, t.invalid_branches),
            (1, 0),
            "{back}: {t:?}"
        );
        assert!(
            scan.diag.tally.get(RuleId::TimingGap).is_none(),
            "{back}: {:?}",
            scan.diag.tally.get(RuleId::TimingGap)
        );
        assert!(scan.diag.tally.passes(Severity::Warning), "{back}");
    }
}

/// The access units of the repository's object fixture, laid after its own
/// first `n` units (review B1's streams): at 1000 and 1200 units both clocks
/// go back 40 000 and 48 000 samples at a valid branch, and nothing is
/// named; at 2400 they go back 96 000, an invalid branch whose output reads
/// as going back, and nothing is named either.
#[test]
fn the_fixture_laid_after_a_part_of_itself_names_no_gap() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-cli/tests/fixtures/authored-scene.mlp");
    let data = std::fs::read(path).expect("the fixture");
    let mut ends = vec![0];
    while let Some(&at) = ends.last() {
        let Some(head) = data.get(at..at + 2) else {
            break;
        };
        let len = usize::from(u16::from_be_bytes([head[0], head[1]]) & 0x0FFF) * 2;
        if len < 4 || at + len > data.len() {
            break;
        }
        ends.push(at + len);
    }
    assert_eq!(ends.len() - 1, 2400, "units of the fixture");
    for (n, valid) in [(1000, (1, 0)), (1200, (1, 0)), (2400, (0, 1))] {
        let end = ends[n.min(ends.len() - 1)];
        let bytes = [&data[..end], &data[..]].concat();
        let scan = scan::scan_with(&Source::memory("again", bytes), 20).expect("scanned");
        let t = &scan.timing_stats;
        assert_eq!((t.valid_branches, t.invalid_branches), valid, "{n}: {t:?}");
        assert!(scan.diag.tally.get(RuleId::TimingGap).is_none(), "{n}");
    }
}
