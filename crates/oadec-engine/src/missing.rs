//! What a stream's own counter or clock shows is missing from it.
//!
//! An E-AC-3 JOC payload carries a counter that goes up by one from frame to
//! frame, and a TrueHD restart header the time its first sample comes out at.
//! Where the one or the other does not follow on, frames or access units are
//! missing that nothing else in the stream tells of: the ones on either side
//! are whole, and the audio is shorter than it was.
//!
//! A [`Missing`] is a report and nothing more: it changes no sample, no
//! verdict and no exit code. Both counts wrap, the counter after 1023 frames
//! and the clock after 65 536 samples, so a length is the shortest that fits
//! them. The clock is read at a restart header alone: what it shows is
//! missing between the one before and that one. Where what is beside it
//! contradicts that length, or the count reads as gone back, the length is
//! `None`: not known, and not guessed.

use std::io::{self, Write};

use oadec_eac3::ProgramFrame;
use oadec_truehd::timing::Branch;
use serde_json::Value;

use crate::decode::gap_samples;
use crate::integrity::{Findings, MISSING_LISTED, Missing, MissingBasis};

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.samples {
            Some(n) => write!(f, "{n} samples")?,
            None => write!(f, "an unknown length")?,
        }
        write!(f, " before byte {}", self.byte_offset)?;
        if let Some(sample) = self.sample {
            write!(f, " (output sample {sample})")?;
        }
        match (self.basis, self.samples) {
            (MissingBasis::JocSequence, Some(_)) => {
                write!(f, ", by the JOC sequence counter, modulo 1023 frames")?;
            }
            (MissingBasis::JocSequence, None) => {
                write!(f, ": the JOC sequence counter does not follow on")?;
            }
            (MissingBasis::OutputTiming, Some(_)) => {
                write!(f, ", by the output timing, modulo 65536 samples")?;
            }
            (MissingBasis::OutputTiming, None) => {
                write!(f, ": the output timing does not follow on")?;
            }
            (MissingBasis::SkippedBytes, _) => {
                write!(f, ": bytes were skipped, and nothing says what they held")?;
            }
        }
        if self.filled {
            write!(f, "; filled with silence")?;
        }
        Ok(())
    }
}

/// The places of a stream at which something is missing: every one counted,
/// the first [`MISSING_LISTED`] kept, so that what it takes does not grow
/// with the stream.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MissingList {
    kept: Vec<Missing>,
    count: u64,
    /// One that was not kept is not filled.
    others_unfilled: bool,
}

impl MissingList {
    /// Counts a place, and keeps it if there is room.
    pub fn push(&mut self, missing: Missing) {
        self.count += 1;
        if self.kept.len() < MISSING_LISTED {
            self.kept.push(missing);
        } else {
            self.others_unfilled |= !missing.filled;
        }
    }

    /// Records every place in `findings`, those that were not kept as well.
    pub fn tell(&self, findings: &mut Findings) {
        for missing in &self.kept {
            findings.miss(*missing);
        }
        if let Some(last) = self.kept.last() {
            for _ in self.kept.len() as u64..self.count {
                findings.miss(Missing {
                    filled: !self.others_unfilled,
                    ..*last
                });
            }
        }
    }

    /// The first places, in the order of the stream.
    #[must_use]
    pub fn kept(&self) -> &[Missing] {
        &self.kept
    }

    /// How many places there are, kept or not.
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    /// The kept places as a report has them.
    #[must_use]
    pub fn to_json(&self) -> Value {
        self.kept.iter().map(Missing::to_json).collect()
    }

    /// Writes the places as the text of a report has them.
    ///
    /// # Errors
    /// What writing gives.
    pub fn print(&self, out: &mut dyn Write) -> io::Result<()> {
        print(&self.kept, self.count, out)
    }
}

/// Places the text of a report has a line each for.
const SAID: usize = 20;

/// Writes a line for each of the first `places`, and one for the rest of
/// `count`; nothing where nothing is missing.
pub(crate) fn print(places: &[Missing], count: u64, out: &mut dyn Write) -> io::Result<()> {
    for missing in places.iter().take(SAID) {
        writeln!(out, "missing: {missing}")?;
    }
    let more = count.saturating_sub(places.len().min(SAID) as u64);
    if more > 0 {
        let s = if more == 1 { "" } else { "s" };
        writeln!(out, "missing: {more} more place{s}")?;
    }
    Ok(())
}

/// The sequence counter of the JOC payloads, followed one frame group at a
/// time.
///
/// The counter of `Pipeline` asks what the decode does at a frame and starts
/// again at every payload; this one asks what is not there. A group without
/// a payload that reads, a concealed one among them, is there all the same
/// and is counted.
#[derive(Debug, Default, Clone)]
pub(crate) struct JocCounter {
    /// The counter of the last payload, and how many values of it the frame
    /// group of that one took.
    last: Option<u16>,
    steps: u64,
    /// Since that group: the frame groups, the bytes between them, and those
    /// of [`Self::skip`].
    since: u64,
    between: u64,
    skipped: u64,
    /// Where the last group ended.
    end: u64,
    /// The groups so far, their own bytes, and those of the shortest.
    groups: u64,
    bytes: u64,
    shortest: u64,
}

impl JocCounter {
    /// Values the counter takes before it comes round: 1 to 1023, as 0 is
    /// for the first frame of a stream (TS 103 420 clause 6.3.3.3).
    const TURN: u64 = 1023;

    /// Takes `frame`, with the counters of its first and last JOC payload,
    /// and gives the samples missing before it: `Some(None)` where something
    /// does not follow on and how much is missing is not known.
    #[allow(
        clippy::option_option,
        reason = "nothing missing, or an unknown length"
    )]
    pub(crate) fn frame(
        &mut self,
        frame: &ProgramFrame,
        payloads: Option<(u16, u16)>,
    ) -> Option<Option<u64>> {
        let own = frame.parts.iter();
        let own = own.map(|part| part.decoded.header.frame_bytes as u64).sum();
        let groups = self.group(frame.offset, own, payloads)?;
        Some(groups.map(|n| n * frame.samples() as u64))
    }

    /// [`Self::frame`] of the group that begins at byte `offset` and has
    /// `own` bytes, in frame groups.
    #[allow(clippy::option_option, reason = "as in `Self::frame`")]
    fn group(
        &mut self,
        offset: u64,
        own: u64,
        payloads: Option<(u16, u16)>,
    ) -> Option<Option<u64>> {
        let (groups, bytes, shortest) = (self.groups, self.bytes, self.shortest);
        if groups > 0 {
            self.between = self.between.saturating_add(offset.saturating_sub(self.end));
        }
        self.end = offset.saturating_add(own);
        self.groups += 1;
        self.bytes = bytes.saturating_add(own);
        self.shortest = if groups == 0 { own } else { shortest.min(own) };
        self.since += 1;
        let (first, last) = payloads?;
        let since = std::mem::take(&mut self.since);
        let between = std::mem::take(&mut self.between);
        let skipped = std::mem::take(&mut self.skipped);
        let steps = (u64::from(last) + Self::TURN - u64::from(first)) % Self::TURN + 1;
        let steps_before = std::mem::replace(&mut self.steps, steps);
        let before = u64::from(self.last.replace(last)?);
        // a group without a payload that reads is taken for one like the last
        let on = 1 + (since - 1) * steps_before;
        // 0 opens a stream: what comes before it is another one, and a frame
        // after some that hold 0 may be the first that counts
        if first == 0 || (before == 0 && u64::from(first) <= on) {
            return None;
        }
        let expected = (before + Self::TURN - 1 + on) % Self::TURN + 1;
        let missing = (u64::from(first) + Self::TURN - expected) % Self::TURN;
        if missing == 0 {
            return None;
        }
        // more than half a turn on is as well a step back, and bytes for
        // more than half a turn say that the counter may have come round
        let half = Self::TURN / 2;
        let room_for_a_turn =
            u128::from(between) * u128::from(groups) > u128::from(bytes) * u128::from(half);
        let one_a_group = steps == 1 && steps_before == 1;
        // and a group that was skipped is not missing
        let skipped_a_group = skipped > 0 && skipped >= shortest;
        let known = missing <= half && one_a_group && !room_for_a_turn && !skipped_a_group;
        Some(known.then_some(missing))
    }

    /// Tells it of `bytes` skipped before the group taken next, among which
    /// there may be a whole one: a reader that holds a syncframe to the sync
    /// word after it skips one right before bytes of no frame.
    pub(crate) fn skip(&mut self, bytes: u64) {
        self.skipped = self.skipped.saturating_add(bytes);
    }

    /// Whether a payload with a counter was met.
    pub(crate) fn counts(&self) -> bool {
        self.last.is_some()
    }
}

/// What is missing before a TrueHD access unit, and what shows it, or `None`
/// where nothing does. `skipped` is what the extractor passed over right
/// before the unit, `delta` how far the output timing of its restart header
/// is from the one the units before it imply, and `branch` how the timing
/// model judged the unit.
///
/// A valid seamless branch is none by itself: its clocks move because two
/// streams meet there, and units lost right before it read the same. Where
/// the units stopped arriving at one before it that began no branch, units
/// are missing there, and with enough of them the clock behind them reads as
/// a valid branch.
pub(crate) fn before_unit(
    skipped: Option<u64>,
    delta: Option<u16>,
    branch: Option<Branch>,
    average_unit_bytes: f64,
    samples_per_unit: u32,
) -> Option<(Option<u64>, MissingBasis)> {
    if let Some(bytes) = skipped {
        // a new peak rate says that a branch was in those bytes, and the
        // clock may have moved with it
        let length = delta
            .filter(|_| !branch.is_some_and(|b| b.rate_change))
            .map(|d| gap_samples(d, bytes, average_unit_bytes, samples_per_unit));
        return match length {
            Some(Some(0)) => None,
            Some(Some(n)) => Some((Some(n), MissingBasis::OutputTiming)),
            Some(None) | None => Some((None, MissingBasis::SkippedBytes)),
        };
    }
    let branch = branch?;
    let delta = u32::from(delta?);
    let whole = delta.is_multiple_of(samples_per_unit);
    if branch.stopped_before && delta != 0 {
        // the clocks of a branch at this header may have moved as well
        let here = branch.input_jump || branch.rate_change;
        let known = whole && delta < 0x8000 && !here;
        let length = known.then_some(u64::from(delta));
        return Some((length, MissingBasis::OutputTiming));
    }
    if branch.is_valid() || branch.rate_change {
        return None;
    }
    // Two timelines that meet do not meet a whole number of units apart. Nor
    // is a clock that went back by whole units, as at a unit that comes twice,
    // a whole number of units forward: its range is no multiple of one.
    if delta == 0 || !whole {
        return None;
    }
    // units lost between two restart headers leave the output timing behind
    // at the second one alone. Where the input timing jumps there as well,
    // both clocks may have gone back together (`TimingModel::unit_gap`).
    let lost_inside = branch.delivery_shortfall.is_some() || !branch.input_jump;
    let known = delta < 0x8000 && lost_inside;
    Some((
        known.then_some(u64::from(delta)),
        MissingBasis::OutputTiming,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_truehd::timing::{BranchConditions, TimingShortfall};
    use serde_json::json;

    /// The counter told `seqs` one group each, of 100 bytes; `None` is a
    /// group without a payload.
    fn follow(seqs: &[Option<u16>]) -> Vec<Option<Option<u64>>> {
        let mut counter = JocCounter::default();
        seqs.iter()
            .enumerate()
            .map(|(i, seq)| counter.group(i as u64 * 100, 100, seq.map(|s| (s, s))))
            .collect()
    }

    #[test]
    fn a_counter_that_counts_on_misses_nothing() {
        let on = |from: u16| Some(from);
        assert!(follow(&[on(0), on(1), on(2)]).iter().all(Option::is_none));
        assert!(
            follow(&[on(1022), on(1023), on(1)])
                .iter()
                .all(Option::is_none)
        );
        // groups that hold the counter at 0, and a group that has none
        assert!(follow(&[on(0), on(0), on(1)]).iter().all(Option::is_none));
        assert!(
            follow(&[on(7), None, None, on(10)])
                .iter()
                .all(Option::is_none)
        );
        assert!(
            follow(&[on(0), None, on(1), on(2)])
                .iter()
                .all(Option::is_none)
        );
        // a new stream begins
        assert!(follow(&[on(7), on(0), on(1)]).iter().all(Option::is_none));
    }

    #[test]
    fn a_counter_that_jumps_on_says_how_many_groups_are_gone() {
        assert_eq!(follow(&[Some(5), Some(7)])[1], Some(Some(1)));
        assert_eq!(follow(&[Some(0), Some(3)])[1], Some(Some(2)));
        assert_eq!(follow(&[Some(1023), Some(4)])[1], Some(Some(3)));
        assert_eq!(follow(&[Some(1020), Some(2)])[1], Some(Some(4)));
        // the concealed group is there, the one after it is not
        assert_eq!(follow(&[Some(5), None, Some(8)])[2], Some(Some(1)));
        assert_eq!(follow(&[Some(1), Some(513)])[1], Some(Some(511)));
    }

    #[test]
    fn a_counter_that_may_have_gone_back_says_no_length() {
        assert_eq!(follow(&[Some(1), Some(514)])[1], Some(None));
        assert_eq!(follow(&[Some(5), Some(5)])[1], Some(None));
        assert_eq!(follow(&[Some(5), Some(4)])[1], Some(None));
    }

    #[test]
    fn bytes_for_more_than_half_a_turn_leave_the_length_open() {
        // groups of 100 bytes in a row, up to byte 400
        let mut counter = JocCounter::default();
        for i in 0..4u16 {
            let taken = counter.group(u64::from(i) * 100, 100, Some((i + 1, i + 1)));
            assert_eq!(taken, None);
        }
        let room = 400 + 100 * 511;
        assert_eq!(
            counter.clone().group(room, 100, Some((6, 6))),
            Some(Some(1))
        );
        assert_eq!(
            counter.clone().group(room + 1, 100, Some((6, 6))),
            Some(None)
        );
        // the bytes before a group without a payload count as well, and only
        // up to the next payload
        assert_eq!(counter.group(room + 1, 100, None), None);
        assert_eq!(counter.group(room + 101, 100, Some((7, 7))), Some(None));
        assert_eq!(counter.group(room + 201, 100, Some((9, 9))), Some(Some(1)));
        // one group says how long a group is
        let mut first = JocCounter::default();
        assert_eq!(first.group(0, 100, Some((1, 1))), None);
        assert_eq!(first.group(60_000, 100, Some((3, 3))), Some(None));
    }

    #[test]
    fn no_bytes_are_too_many_to_count() {
        let mut counter = JocCounter::default();
        assert_eq!(counter.group(5, 1, Some((1, 1))), None);
        assert_eq!(counter.group(u64::MAX, 1, None), None);
        // offsets that go back leave no bytes between the groups
        assert_eq!(counter.group(0, u64::MAX, None), None);
        assert_eq!(counter.group(9, u64::MAX, Some((5, 5))), Some(Some(1)));
        counter.skip(u64::MAX);
        counter.skip(u64::MAX);
        assert_eq!(counter.group(9, 1, Some((7, 7))), Some(None));
    }

    #[test]
    fn a_whole_group_among_skipped_bytes_is_not_missing() {
        let after = |skipped: &[u64], held: bool| {
            let mut counter = JocCounter::default();
            assert_eq!(counter.group(0, 120, Some((1, 1))), None);
            assert_eq!(counter.group(120, 80, Some((2, 2))), None);
            let mut seq = 4;
            for (i, bytes) in skipped.iter().enumerate() {
                counter.skip(*bytes);
                if held && i == 0 {
                    assert_eq!(counter.group(300, 100, None), None);
                    seq += 1;
                }
            }
            counter.group(500, 100, Some((seq, seq))).unwrap()
        };
        // the shortest group had 80 bytes
        assert_eq!(after(&[], false), Some(1));
        assert_eq!(after(&[79], false), Some(1));
        assert_eq!(after(&[80], false), None);
        assert_eq!(after(&[40, 40], false), None);
        assert_eq!(after(&[80], true), None);
    }

    #[test]
    fn a_group_of_two_payloads_is_two_steps_of_the_counter() {
        let mut counter = JocCounter::default();
        let mut at = 0;
        let mut take = |payloads| {
            at += 100;
            counter.group(at, 100, payloads)
        };
        assert_eq!(take(Some((1022, 1023))), None);
        assert_eq!(take(Some((1, 2))), None);
        assert_eq!(take(None), None);
        assert_eq!(take(Some((5, 6))), None);
        assert_eq!(take(Some((9, 10))), Some(None));
        assert_eq!(take(Some((12, 12))), Some(None));
        assert_eq!(take(Some((14, 14))), Some(Some(1)));
        assert_eq!(take(Some((16, 17))), Some(None));
    }

    fn branch(input_jump: bool, delta: u16) -> Branch {
        Branch {
            unit: 9,
            input_jump,
            output_jump: true,
            output_delta: delta,
            rate_change: false,
            prev_advance: 0,
            advance: 0,
            conditions: BranchConditions::default(),
            delivery_shortfall: None,
            stopped_before: false,
        }
    }

    fn clock(b: Branch) -> Option<(Option<u64>, MissingBasis)> {
        before_unit(None, Some(b.output_delta), Some(b), 400.0, 40)
    }

    #[test]
    fn an_invalid_jump_of_the_output_timing_alone_is_units_gone() {
        let timing = MissingBasis::OutputTiming;
        assert_eq!(clock(branch(false, 40)), Some((Some(40), timing)));
        assert_eq!(
            clock(branch(false, 0x8000 - 8)),
            Some((Some(32_760), timing))
        );
        assert_eq!(clock(branch(false, 0x8000 + 32)), Some((None, timing)));
        // both clocks moved: they may have gone back together
        assert_eq!(clock(branch(true, 6_200)), Some((None, timing)));
        let short = Branch {
            delivery_shortfall: Some(TimingShortfall {
                unit: 4,
                samples: 9,
            }),
            ..branch(true, 6_200)
        };
        assert_eq!(clock(short), Some((Some(6_200), timing)));
    }

    #[test]
    fn units_that_stopped_arriving_before_a_jump_are_gone_whatever_it_reads_as() {
        let timing = MissingBasis::OutputTiming;
        let sound = BranchConditions {
            advance_step: true,
            fifo_duration: true,
            within_75ms: true,
            data_rate: true,
        };
        for (delta, input_jump, rate_change, samples) in [
            (32_760, false, false, Some(32_760)),
            (32_800, false, false, None),
            (6_224, false, false, None),
            (32_760, true, false, None),
            (32_760, false, true, None),
        ] {
            let stopped = Branch {
                conditions: sound,
                rate_change,
                stopped_before: true,
                ..branch(input_jump, delta)
            };
            assert_eq!(clock(stopped), Some((samples, timing)), "{delta}");
        }
        let still = Branch {
            stopped_before: true,
            ..branch(true, 0)
        };
        assert_eq!(clock(still), None);
    }

    #[test]
    fn a_branch_a_splice_and_a_repeated_unit_miss_nothing() {
        let sound = Branch {
            conditions: BranchConditions {
                advance_step: true,
                fifo_duration: true,
                within_75ms: true,
                data_rate: true,
            },
            ..branch(true, 6_200)
        };
        assert_eq!(clock(sound), None);
        let rate = Branch {
            rate_change: true,
            ..branch(false, 40)
        };
        assert_eq!(clock(rate), None);
        assert_eq!(clock(branch(false, 41)), None);
        assert_eq!(clock(branch(false, 0)), None);
        assert_eq!(clock(branch(false, 65_496)), None);
        // no restart header, no reading
        assert_eq!(
            before_unit(None, None, Some(branch(false, 40)), 400.0, 40),
            None
        );
    }

    #[test]
    fn skipped_bytes_need_the_clock_to_agree() {
        let at = |delta, bytes| before_unit(Some(bytes), delta, None, 400.0, 40);
        assert_eq!(at(Some(0), 100), None);
        let timing = MissingBasis::OutputTiming;
        assert_eq!(at(Some(6_200), 155 * 400), Some((Some(6_200), timing)));
        let alone = Some((None, MissingBasis::SkippedBytes));
        assert_eq!(at(Some(1_000), 900 * 400), alone);
        let rate = Branch {
            rate_change: true,
            ..branch(false, 6_200)
        };
        let bytes = Some(155 * 400);
        assert_eq!(
            before_unit(bytes, Some(6_200), Some(rate), 400.0, 40),
            alone
        );
        assert_eq!(at(None, 400), alone);
    }

    #[test]
    fn a_list_counts_every_place_and_keeps_the_first() {
        let place = |n: u64| Missing {
            byte_offset: n,
            sample: Some(n * 2),
            samples: Some(1536),
            filled: false,
            basis: MissingBasis::JocSequence,
        };
        let mut list = MissingList::default();
        let mut said = Vec::new();
        list.print(&mut said).unwrap();
        assert!(said.is_empty());
        for n in 0..300 {
            list.push(place(n));
        }
        assert_eq!((list.count(), list.kept().len()), (300, 256));
        list.print(&mut said).unwrap();
        let said = String::from_utf8(said).unwrap();
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(
            lines[1],
            "missing: 1536 samples before byte 1 (output sample 2), by the JOC sequence counter, modulo 1023 frames"
        );
        assert_eq!((lines.len(), lines[20]), (21, "missing: 280 more places"));
        let mut one_more = Vec::new();
        print(&list.kept()[..21], 21, &mut one_more).unwrap();
        assert!(one_more.ends_with(b"\nmissing: 1 more place\n"));
        let mut findings = Findings::default();
        findings.miss(place(900));
        list.tell(&mut findings);
        assert_eq!(
            (findings.missing_count(), findings.missing().len()),
            (301, 256)
        );
        assert_eq!(findings.missing()[1], place(0));
        let unknown = Missing {
            sample: None,
            samples: None,
            basis: MissingBasis::OutputTiming,
            ..place(3)
        };
        assert_eq!(
            unknown.to_string(),
            "an unknown length before byte 3: the output timing does not follow on"
        );
        assert_eq!(
            unknown.to_json(),
            json!({"byte_offset": 3, "sample": null, "samples": null, "filled": false, "basis": "output_timing"})
        );
    }
}
