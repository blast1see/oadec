//! The timing model of a stream: input and output timing, FIFO occupancy,
//! timing jumps, seamless branches and duplicate access units.
//!
//! Every access unit carries `input_timing` (the sample clock at which its
//! bytes enter the decoder FIFO); every restart header carries `output_timing`
//! (the sample clock at which the first sample of that access unit leaves). In
//! a continuous stream both advance by `samples_per_au` per access unit. A
//! Blu-ray with seamless branching concatenates segments that were encoded
//! separately: at the splice both clocks jump. The jump is a valid *seamless
//! branch* when the decoder FIFO cannot under- or overflow across it, which
//! the four conditions below express; otherwise the stream simply restarts.
//!
//! Formulas as the other public decoder applies them (re-derived here):
//! `fifo_duration = ceil((length_words << 8) / peak_data_rate)` in samples,
//! `advance = (output_timing − samples_per_au − input_timing) mod 2^16`,
//! `samples_per_75ms = ceil(3 · fs / 40)`.

use crate::au::StreamConfig;
use crate::presentation::MAX_PRESENTATIONS;
use crate::sync::MajorSync;

/// Stream parameters the model needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamTiming {
    /// Samples per access unit.
    pub samples_per_au: u32,
    /// Sampling frequency in Hz.
    pub sampling_frequency: u32,
    /// `peak_data_rate` as coded (15 bits; the bit rate is `(rate · fs + 8) >> 4`).
    pub peak_data_rate: u32,
    /// `variable_rate`.
    pub variable_rate: bool,
}

impl StreamTiming {
    /// Parameters from a major sync and its stream configuration.
    #[must_use]
    pub fn new(ms: &MajorSync, config: &StreamConfig) -> Self {
        Self {
            samples_per_au: u32::from(config.samples_per_au),
            sampling_frequency: config.sampling_frequency,
            peak_data_rate: u32::from(ms.peak_data_rate),
            variable_rate: ms.variable_rate,
        }
    }

    /// Samples in 75 ms, rounded up.
    #[must_use]
    pub fn samples_per_75ms(&self) -> u32 {
        (self.sampling_frequency * 3).div_ceil(40)
    }

    /// FIFO duration in samples of an access unit of `length_words` words.
    #[must_use]
    pub fn fifo_duration(&self, length_words: u32) -> u32 {
        if self.peak_data_rate == 0 {
            0
        } else {
            (length_words << 8).div_ceil(self.peak_data_rate)
        }
    }
}

/// The four conditions a seamless branch has to meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BranchConditions {
    /// `advance <= prev_advance + 3/4 samples_per_au`.
    pub advance_step: bool,
    /// `advance <= prev_advance + samples_per_au − prev_fifo_duration`.
    pub fifo_duration: bool,
    /// `advance <= samples_per_75ms − samples_per_au`.
    pub within_75ms: bool,
    /// `prev_length_words << 8 <= prev_peak_data_rate · input_timing_interval`,
    /// the interval not 0: a unit delivered in no time is over any rate.
    pub data_rate: bool,
}

impl BranchConditions {
    /// Whether every condition holds.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.advance_step && self.fifo_duration && self.within_75ms && self.data_rate
    }
}

/// A timing jump and how it was judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Branch {
    /// Access unit index (0-based) at which the jump was seen.
    pub unit: u64,
    /// The input timing jumped (interval outside the continuous range).
    pub input_jump: bool,
    /// The output timing of the restart header was not the expected one.
    pub output_jump: bool,
    /// Output timing jump read forward modulo 65 536 samples.
    pub output_delta: u16,
    /// The access unit's major sync declared a different peak data rate. A
    /// stream may change it at a branch and nowhere else, so the change is the
    /// stream saying that this access unit is one.
    pub rate_change: bool,
    /// `advance` before the jump.
    pub prev_advance: u32,
    /// `advance` after the jump.
    pub advance: u32,
    /// The conditions.
    pub conditions: BranchConditions,
    /// Delivery evidence that makes this same-rate jump invalid.
    pub delivery_shortfall: Option<TimingShortfall>,
    /// The access units stopped arriving for more than 75 ms at one between
    /// the last restart header and this one, where no branch can be, or one
    /// there arrived after its output time ([`TimingShortfall`]) and the
    /// peak data rate is the same. It says that units are missing there and
    /// is no part of the verdict: a wait of half the range of the clock and
    /// more leaves the conditions above nothing to judge this jump by, and
    /// one of a whole turn and more reads as a short one.
    pub stopped_before: bool,
}

/// The first suspect access unit of a restart interval and its sample shortfall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingShortfall {
    pub unit: u64,
    pub samples: u32,
}

impl Branch {
    /// Whether the jump is a valid seamless branch.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.conditions.is_valid() && self.delivery_shortfall.is_none()
    }

    /// A valid branch with an output jump and no peak data rate change.
    #[must_use]
    pub fn is_same_rate_jump(&self) -> bool {
        self.output_jump && !self.rate_change && self.is_valid()
    }
}

/// What the model says about a restart header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestartTiming {
    /// The output timing differed from the one implied by the previous restart
    /// header of the substream.
    pub output_jump: bool,
    /// How far the header's output timing is from the one the access units
    /// since the last restart header imply, modulo 65 536 samples (none at
    /// the first header of a substream): the samples a gap lost, when one did.
    pub output_delta: Option<u16>,
    /// The output timing equals the previous restart header's (a duplicate
    /// access unit candidate; the decoder confirms by comparing samples).
    pub duplicate_timing: bool,
    /// The access unit was judged as a branch (valid or not) at this header.
    pub branch: Option<Branch>,
    /// The first late unit in the interval just closed without an error.
    pub missed_output: Option<TimingShortfall>,
}

/// The model.
#[derive(Debug, Clone)]
pub struct TimingModel {
    config: StreamTiming,
    units: u64,
    has_prev: bool,
    input_timing: u16,
    prev_input_timing: u16,
    length_words: u32,
    prev_length_words: u32,
    fifo: u32,
    prev_fifo: u32,
    advance: Option<u32>,
    prev_advance: Option<u32>,
    first_late: Option<TimingShortfall>,
    first_short_wait: Option<u64>,
    /// See [`Branch::stopped_before`].
    stopped: bool,
    input_jump: bool,
    /// Implied output timing of the current access unit per substream.
    implied: [Option<u16>; MAX_PRESENTATIONS],
    /// Output timing at the previous restart header per substream.
    last_output_timing: [Option<u16>; MAX_PRESENTATIONS],
    judged_this_unit: bool,
    valid_branch_this_unit: bool,
    /// The branch judged in the access unit being read, for every restart
    /// header of it and not only the one it was judged at.
    unit_branch: Option<Branch>,
    unit_missed_output: Option<TimingShortfall>,
    /// A major sync declared a new peak data rate and the access unit it opens
    /// has not begun yet.
    rate_changed: bool,
    /// That change, for the access unit being read.
    rate_changed_this_unit: bool,
    /// The input timing interval of the access unit being read, from the
    /// one before it (0 at the first unit).
    interval: u32,
    /// See [`TimingModel::late_arrival`].
    late_arrival: Option<u32>,
    /// How late this access unit is where that says no loss.
    behind: u32,
    /// The access unit being read could not be parsed, and so the one before
    /// it: nothing but four bits of parity holds the input timing.
    unread: bool,
    prev_unread: bool,
    /// The gap judged in the access unit being read ([`TimingModel::unit_gap`]).
    unit_gap: Option<u32>,
    /// The peak data rate the previous access unit's bytes were carried at,
    /// which is what the data-rate condition measures them against. It differs
    /// from the rate in force only in an access unit whose major sync changed
    /// it, which is the one place the condition is asked about a branch.
    prev_peak_data_rate: u32,
    /// The first [`TimingModel::KEPT_BRANCHES`] jumps seen, in order. Every
    /// jump is counted ([`TimingModel::valid_branches`],
    /// [`TimingModel::invalid_branches`]) and the last two are known
    /// ([`TimingModel::recent_branch_units`]); the jumps past these are not
    /// kept (round 8, P2).
    pub branches: Vec<Branch>,
    /// Jumps judged valid seamless branches, and the others.
    valid: u64,
    invalid: u64,
    /// The access units of the last two jumps, the latest first.
    recent: [Option<u64>; 2],
    /// Access units whose input timing jumped.
    pub input_jumps: u64,
    /// Restart headers whose output timing jumped.
    pub output_jumps: u64,
    /// Peak data rate changes at major syncs.
    pub peak_rate_changes: u64,
}

impl TimingModel {
    /// Branches the model keeps in full: as many as `verify` reports. Every
    /// branch is counted whatever is kept (round 8, P2).
    pub const KEPT_BRANCHES: usize = 64;

    /// Creates the model for a stream.
    #[must_use]
    pub fn new(config: StreamTiming) -> Self {
        Self {
            prev_peak_data_rate: config.peak_data_rate,
            config,
            units: 0,
            has_prev: false,
            input_timing: 0,
            prev_input_timing: 0,
            length_words: 0,
            prev_length_words: 0,
            fifo: 0,
            prev_fifo: 0,
            advance: None,
            prev_advance: None,
            first_late: None,
            first_short_wait: None,
            stopped: false,
            input_jump: false,
            implied: [None; MAX_PRESENTATIONS],
            last_output_timing: [None; MAX_PRESENTATIONS],
            judged_this_unit: false,
            valid_branch_this_unit: false,
            unit_branch: None,
            unit_missed_output: None,
            rate_changed: false,
            rate_changed_this_unit: false,
            interval: 0,
            late_arrival: None,
            behind: 0,
            unread: false,
            prev_unread: false,
            unit_gap: None,
            branches: Vec::new(),
            valid: 0,
            invalid: 0,
            recent: [None; 2],
            input_jumps: 0,
            output_jumps: 0,
            peak_rate_changes: 0,
        }
    }

    /// The parameters in force.
    #[must_use]
    pub fn config(&self) -> &StreamTiming {
        &self.config
    }

    /// Adopts the parameters of a new major sync.
    pub fn update_config(&mut self, config: StreamTiming) {
        if config.peak_data_rate != self.config.peak_data_rate && self.has_prev {
            self.peak_rate_changes += 1;
            // A stream may change the rate it declares at a branch and nowhere
            // else, so the change is the stream saying this access unit is one.
            // It is rare: 21 of the 23 TrueHD clips measured never change it.
            self.rate_changed = true;
        }
        // The previous access unit's bytes were carried at the rate in force
        // before this major sync, and that is what the data-rate condition
        // measures them against.
        self.prev_peak_data_rate = self.config.peak_data_rate;
        self.config = config;
    }

    /// Starts the model again at a major sync that changes the configuration
    /// of the stream (a decoder that follows the change, `OnConfigChange::Continue`).
    ///
    /// What was counted stays counted: the units, the jumps and the branches
    /// seen. What judges continuity starts again, as it does for a new
    /// stream: the input timing of the unit before, and the output timing of
    /// each substream's last restart header. Under another configuration the
    /// timing before the change says nothing of the timing after it, and the
    /// first restart header of each substream has no output delta.
    pub fn begin_again(&mut self, config: StreamTiming) {
        let counted = (
            self.units,
            std::mem::take(&mut self.branches),
            (self.valid, self.invalid, self.recent),
            self.input_jumps,
            self.output_jumps,
            self.peak_rate_changes,
        );
        *self = Self::new(config);
        (
            self.units,
            self.branches,
            (self.valid, self.invalid, self.recent),
            self.input_jumps,
            self.output_jumps,
            self.peak_rate_changes,
        ) = counted;
    }

    /// How late a unit is that begins to arrive at `input_timing`, after the
    /// one before it, and whether that is a [`TimingModel::late_arrival`].
    fn lateness(&self, input_timing: u16) -> (u32, bool) {
        if !self.has_prev || self.prev_unread {
            return (0, false);
        }
        let spa = self.config.samples_per_au;
        let interval = u32::from(input_timing.wrapping_sub(self.prev_input_timing));
        let late = interval.saturating_sub(spa.max(self.prev_fifo));
        (late, late > self.behind + spa / 5)
    }

    /// Whether the unit to come is late ([`TimingModel::late_arrival`]) if it
    /// begins to arrive at `input_timing`.
    #[must_use]
    pub fn would_be_late(&self, input_timing: u16) -> bool {
        self.lateness(input_timing).1
    }

    /// Starts an access unit; returns whether its input timing jumped.
    pub fn begin_unit(&mut self, input_timing: u16, length_words: u32) -> bool {
        let spa = self.config.samples_per_au;
        self.input_timing = input_timing;
        self.length_words = length_words;
        self.fifo = self.config.fifo_duration(length_words);
        self.judged_this_unit = false;
        self.valid_branch_this_unit = false;
        self.unit_branch = None;
        self.unit_missed_output = None;
        self.unit_gap = None;
        let (late, lost) = self.lateness(input_timing);
        self.late_arrival = lost.then_some(late);
        self.behind = if lost { 0 } else { late };
        self.interval = 0;
        // The major sync of this access unit, if it carried one, was read
        // before the unit began.
        self.rate_changed_this_unit = std::mem::take(&mut self.rate_changed);
        self.input_jump = false;
        if self.has_prev {
            let interval = u32::from(input_timing.wrapping_sub(self.prev_input_timing));
            self.interval = interval;
            let too_short = interval < spa >> 2;
            let under_fifo = interval < self.prev_fifo;
            // The previous access unit had to arrive during this interval, and
            // it was carried at the rate in force while it was being delivered:
            // the rate this major sync replaced, not the one it declares.
            let over_rate = self.config.variable_rate
                && (u64::from(self.prev_length_words) << 8)
                    > u64::from(interval) * u64::from(self.prev_peak_data_rate);
            let too_long = interval > self.config.samples_per_75ms();
            self.input_jump = too_short || under_fifo || over_rate || too_long;
            if self.input_jump {
                self.input_jumps += 1;
            }
            // The advance of this unit follows from the last one's: the output
            // clock moves on by samples_per_au and the input clock by
            // `interval`. Without this, a unit with no restart header kept the
            // advance of the last restart -- up to 128 units stale in a
            // variable-rate stream -- and a branch was judged against that.
            if let Some(a) = self.advance {
                self.advance = Some((a + spa).wrapping_sub(interval) & 0xFFFF);
            }
        }
        for implied in self.implied.iter_mut().flatten() {
            *implied = implied.wrapping_add(spa as u16);
        }
        self.input_jump
    }

    /// Starts an access unit whose header reads and the rest of it does not.
    /// Its input timing keeps the clock going and is no evidence of a loss.
    pub fn begin_unread_unit(&mut self, input_timing: u16, length_words: u32) -> bool {
        let jumped = self.begin_unit(input_timing, length_words);
        self.late_arrival = None;
        self.unread = true;
        jumped
    }

    /// An access unit that cannot be read comes here and is not given: when
    /// the one after it arrives is no evidence of a loss, and how late the
    /// one before it was says nothing any more.
    pub fn pass_unread_unit(&mut self) {
        self.prev_unread = true;
    }

    /// The samples by which the access unit being read began to arrive too
    /// late to be the one after the unit before it. A unit begins to arrive
    /// no later than the longer of an access unit's samples and the time the
    /// one before it takes at the peak data rate; one that does, or that goes
    /// back, does not follow it. Where an encoder lets its buffer run empty, units
    /// come late one after the other with none missing, each by a little more:
    /// one is known of nine samples of forty, and no step of more than five.
    /// So a fifth of a unit's samples is allowed over how late the unit before
    /// was.
    ///
    /// Two streams may meet at a restart header, where this says nothing. At
    /// a unit without one, access units are missing right before it. How many
    /// is not known from this: units arrive ahead of their time by no fixed
    /// amount.
    #[must_use]
    pub fn late_arrival(&self) -> Option<u32> {
        self.late_arrival
    }

    /// Whether the current access unit's input timing jumped.
    #[must_use]
    pub fn input_jump(&self) -> bool {
        self.input_jump
    }

    /// Whether the current access unit was judged a valid seamless branch.
    #[must_use]
    pub fn valid_branch(&self) -> bool {
        self.valid_branch_this_unit
    }

    /// Registers the restart header of `substream` in the current access unit.
    pub fn restart_header(&mut self, substream: usize, output_timing: u16) -> RestartTiming {
        let spa = self.config.samples_per_au;
        let mut r = RestartTiming {
            duplicate_timing: self.last_output_timing[substream] == Some(output_timing),
            output_delta: self.implied[substream].map(|e| output_timing.wrapping_sub(e)),
            ..RestartTiming::default()
        };
        if let Some(expected) = self.implied[substream]
            && expected != output_timing
        {
            r.output_jump = true;
            self.output_jumps += 1;
        }
        self.implied[substream] = Some(output_timing);
        self.last_output_timing[substream] = Some(output_timing);

        // The advance is measured once per access unit, at its first restart header.
        if self.advance.is_none() || !self.judged_this_unit {
            let advance = u32::from(
                output_timing
                    .wrapping_sub(spa as u16)
                    .wrapping_sub(self.input_timing),
            );
            self.advance = Some(advance);
            let late = self.first_late.take();
            let short_wait = self.first_short_wait.take();
            let came_late = !self.rate_changed_this_unit && late.is_some();
            let stopped_before = std::mem::take(&mut self.stopped) || came_late;
            let mut delivery_shortfall = None;
            if !self.rate_changed_this_unit {
                if r.output_delta.is_some_and(|delta| {
                    delta > 0 && delta < 0x8000 && u32::from(delta).is_multiple_of(spa)
                }) {
                    delivery_shortfall = late.or_else(|| {
                        let unit = short_wait?;
                        // Signed: the first unit after the jump can be late.
                        let wait = |a| i32::from((a + spa) as u16 as i16);
                        let interval = wait(self.prev_advance?) + spa as i32 - wait(advance);
                        let shortfall = self.prev_fifo as i32 - interval;
                        (shortfall > 0).then_some(TimingShortfall {
                            unit,
                            samples: shortfall as u32,
                        })
                    });
                }
                if delivery_shortfall.is_none() {
                    r.missed_output = late;
                }
            }
            if r.missed_output.is_some() {
                self.unit_missed_output = r.missed_output;
            }
            if (r.output_jump || self.input_jump || self.rate_changed_this_unit)
                && !self.judged_this_unit
                && self.has_prev
            {
                let prev_advance = self.prev_advance.unwrap_or(advance);
                let interval = (spa.wrapping_add(prev_advance).wrapping_sub(advance)) & 0xFFFF;
                // Each condition is judged on its own, an interval of 0
                // included. Such an interval delivers the unit before in no
                // time, which is over any rate however few its words, so the
                // data-rate condition fails there and the branch is invalid
                // whatever the other three say: the four used to be reported
                // failed together, one of them wrongly where the advance was
                // within 75 ms, and the judgement is the one it was.
                let fifo_limit = (prev_advance + spa).checked_sub(self.prev_fifo);
                let limit_75 = self.config.samples_per_75ms().checked_sub(spa);
                let conditions = BranchConditions {
                    advance_step: advance <= prev_advance + 3 * (spa >> 2),
                    fifo_duration: fifo_limit.is_some_and(|l| advance <= l),
                    within_75ms: limit_75.is_some_and(|l| advance <= l),
                    data_rate: interval > 0
                        && (u64::from(self.prev_length_words) << 8)
                            <= u64::from(self.prev_peak_data_rate) * u64::from(interval),
                };
                debug_assert!(
                    interval > 0 || !conditions.is_valid(),
                    "a branch whose unit before it was delivered in no time is never valid"
                );
                let branch = Branch {
                    unit: self.units,
                    input_jump: self.input_jump,
                    output_jump: r.output_jump,
                    output_delta: r.output_delta.unwrap_or(0),
                    rate_change: self.rate_changed_this_unit,
                    prev_advance,
                    advance,
                    conditions,
                    delivery_shortfall,
                    stopped_before,
                };
                self.valid_branch_this_unit = branch.is_valid();
                if branch.is_valid() {
                    self.valid += 1;
                } else {
                    self.invalid += 1;
                }
                if self.branches.len() < Self::KEPT_BRANCHES {
                    self.branches.push(branch);
                }
                self.recent = [Some(branch.unit), self.recent[0]];
                self.unit_branch = Some(branch);
                // A valid branch is no gap: its clocks may as well have
                // gone back together ([`Self::gap_at`]).
                self.unit_gap = if branch.is_valid() {
                    None
                } else {
                    self.gap_at(r.output_delta)
                };
            }
            self.judged_this_unit = true;
        }
        // The branch is a property of the access unit. Every substream restarts
        // at a splice and the lossless check word of each spans it, so a branch
        // judged at one restart header holds for all of them; the decoder skips
        // the check word where the branch is. Handing it to the one header it
        // was judged at left the others comparing a check word across the
        // splice, and which header that is depends on the presentation being
        // decoded, so presentations disagreed on the same access unit.
        r.branch = self.unit_branch;
        r
    }

    /// The gap of a jump whose restart header's output timing is `delta`
    /// samples past the time the access units before it imply: both clocks
    /// move on, the input one by more than 75 ms (the access units stopped
    /// arriving for that long) and less than half its period, and the output
    /// one forward, so the timeline the stream codes has `delta` samples in
    /// it that no access unit fills. A clock that moves back (a difference
    /// of 2^15 or more, read as negative) is no gap. Both clocks are 16 bits
    /// and nothing wider in the stream says how far they went: two clocks
    /// that go back `65536 - delta` samples together read as two that move
    /// on `delta`, which a stream laid after a part of itself does at a
    /// valid branch. So only a jump that is not a valid branch is asked for
    /// its gap ([`Self::restart_header`]), where the reading forward is the
    /// one the units cut out of a stream make (round 11, review B1). Dolby's
    /// description gives every access unit its output time (section 2.7) and
    /// says nothing of a hole between two of them, so this is named and
    /// judges nothing.
    fn gap_at(&self, delta: Option<u16>) -> Option<u32> {
        let delta = u32::from(delta?);
        (self.interval > self.config.samples_per_75ms()
            && self.interval < 0x8000
            && delta > 0
            && delta < 0x8000)
            .then_some(delta)
    }

    /// Ends the current access unit.
    pub fn end_unit(&mut self) {
        self.prev_input_timing = self.input_timing;
        self.prev_length_words = self.length_words;
        self.prev_fifo = self.fifo;
        self.prev_peak_data_rate = self.config.peak_data_rate;
        self.stopped |= !self.judged_this_unit && self.interval > self.config.samples_per_75ms();
        if let Some(current) = self.advance {
            // A wait shorter than one unit makes advance negative. With an
            // input interval below half a turn, it wraps into the upper half.
            if current >= 0x8000 && !self.judged_this_unit {
                self.remember_short_wait();
            }
            self.prev_advance = Some(current);
        }
        self.has_prev = true;
        self.prev_unread = std::mem::take(&mut self.unread);
        self.units += 1;
    }

    fn remember_short_wait(&mut self) {
        if self.interval < 0x8000
            && let Some(a) = self.prev_advance
            && self.first_late.is_none()
        {
            let spa = self.config.samples_per_au;
            let prior_wait = (a + spa) & 0xFFFF;
            if self.interval > prior_wait && prior_wait <= self.config.samples_per_75ms() {
                let wait = (prior_wait + spa) as i32 - self.interval as i32;
                if wait < 0 {
                    self.first_late = Some(TimingShortfall {
                        unit: self.units,
                        samples: wait.unsigned_abs(),
                    });
                } else if self.first_short_wait.is_none() {
                    self.first_short_wait = Some(self.units);
                }
            }
        }
    }

    /// The first late unit in the open restart interval, if the stream ends here.
    #[must_use]
    pub fn pending_missed_output(&self) -> Option<TimingShortfall> {
        self.first_late
    }

    /// Access units seen.
    #[must_use]
    pub fn units(&self) -> u64 {
        self.units
    }

    /// Valid seamless branches seen.
    #[must_use]
    pub fn valid_branches(&self) -> usize {
        self.valid as usize
    }

    /// Jumps that were not valid branches.
    #[must_use]
    pub fn invalid_branches(&self) -> usize {
        self.invalid as usize
    }

    /// The jump judged in the access unit being read, or in the one just
    /// ended until the next begins: the one a pass that names each jump at
    /// its unit reads, whatever the model keeps of the jumps before it.
    #[must_use]
    pub fn unit_branch(&self) -> Option<Branch> {
        self.unit_branch
    }

    /// The first late unit, if a restart closed its interval in the current
    /// access unit without attaching the shortfall to a branch.
    #[must_use]
    pub fn unit_missed_output(&self) -> Option<TimingShortfall> {
        self.unit_missed_output
    }

    /// The gap in the timeline the stream codes at the jump judged in the
    /// access unit being read, in samples, or in the one just ended until the
    /// next begins: both clocks moved on together, the input one by more than
    /// 75 ms, and the output timing came that many samples later than the
    /// units before it end; only at a jump that is not a valid branch, as a
    /// valid one may be two clocks gone back together. The decode gives the
    /// units on either side of the gap one after the other and nothing for
    /// the gap itself.
    #[must_use]
    pub fn unit_gap(&self) -> Option<u32> {
        self.unit_gap
    }

    /// The access units of the last two jumps seen, the latest first: where a
    /// bitstream that a branch opens may begin with its major syncs one unit
    /// apart.
    pub fn recent_branch_units(&self) -> impl Iterator<Item = u64> {
        self.recent.into_iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> StreamTiming {
        StreamTiming {
            samples_per_au: 40,
            sampling_frequency: 48000,
            peak_data_rate: 0x0800,
            variable_rate: true,
        }
    }

    /// Feeds `n` continuous access units with a restart header every 8.
    fn run_continuous(m: &mut TimingModel, start_in: u16, start_out: u16, n: u32) {
        for k in 0..n {
            let input = start_in.wrapping_add((k * 40) as u16);
            let output = start_out.wrapping_add((k * 40) as u16);
            assert!(!m.begin_unit(input, 300));
            if k % 8 == 0 {
                let r = m.restart_header(0, output);
                assert!(!r.output_jump, "unit {k}");
                assert!(r.branch.is_none(), "unit {k}");
            }
            m.end_unit();
        }
    }

    #[test]
    fn a_continuous_stream_has_no_jumps() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 100);
        assert_eq!(m.input_jumps, 0);
        assert_eq!(m.output_jumps, 0);
        assert!(m.branches.is_empty());
        assert_eq!(m.units(), 100);
    }

    #[test]
    fn a_continuous_clock_wrap_does_not_exhaust_the_advance() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 65496, 0, 17);
        assert!(m.pending_missed_output().is_none());
        assert_eq!((m.input_jumps, m.output_jumps), (0, 0));
        assert!(m.branches.is_empty());
    }

    #[test]
    fn a_unit_arrives_no_later_than_the_one_before_it_lets_it() {
        // `words` take ceil(words * 256 / 0x0800) = words / 8 samples
        for (words, latest) in [(1, 40), (320, 40), (321, 41), (800, 100)] {
            let late = |interval: u16| {
                let mut m = TimingModel::new(cfg());
                assert!(!m.begin_unit(65_500, words));
                assert_eq!(m.late_arrival(), None, "the first unit");
                m.end_unit();
                m.begin_unit(65_500u16.wrapping_add(interval), 1);
                let late = m.late_arrival();
                m.end_unit();
                m.begin_unit(65_500u16.wrapping_add(interval + 40), 1);
                assert_eq!(m.late_arrival(), None, "said of one unit");
                late
            };
            assert_eq!(late(10), None);
            assert_eq!(late(latest), None, "{words} words");
            assert_eq!(late(latest + 8), None, "{words} words");
            assert_eq!(late(latest + 9), Some(9), "{words} words");
            // the clock counts modulo 65 536: one that goes back is late
            assert_eq!(late(65_000), Some(65_000 - u32::from(latest)));
        }
    }

    #[test]
    fn a_fifth_of_a_unit_is_allowed_at_every_rate() {
        for samples in [40u16, 80, 160] {
            let config = StreamTiming {
                samples_per_au: samples.into(),
                sampling_frequency: 1_200 * u32::from(samples),
                ..cfg()
            };
            for (late, told) in [(samples / 5, false), (samples / 5 + 1, true)] {
                let mut m = TimingModel::new(config);
                m.begin_unit(0, 1);
                m.end_unit();
                m.begin_unit(samples + late, 1);
                let want = told.then_some(u32::from(late));
                assert_eq!(m.late_arrival(), want, "{samples}");
            }
        }
    }

    #[test]
    fn a_unit_passed_over_is_no_evidence_either() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 0, 40, 8);
        m.begin_unit(326, 1);
        m.end_unit();
        m.pass_unread_unit();
        // the units after it, and how late the one before it was is forgotten
        for (at, late) in [(410, None), (459, Some(9))] {
            m.begin_unit(at, 1);
            assert_eq!(m.late_arrival(), late, "{at}");
            m.end_unit();
        }
    }

    #[test]
    fn units_that_fall_behind_little_by_little_follow_each_other() {
        let mut m = TimingModel::new(cfg());
        let mut time = 0;
        m.begin_unit(time, 1);
        m.end_unit();
        // the last is 9 samples more behind than the one before it
        for (interval, late) in [
            (45, None),
            (53, None),
            (57, None),
            (52, None),
            (61, Some(21)),
            // what follows the loss is held to no unit before it
            (49, Some(9)),
            (40, None),
        ] {
            time += interval;
            m.begin_unit(time, 1);
            assert_eq!(m.late_arrival(), late, "{interval}");
            m.end_unit();
        }
    }

    #[test]
    fn a_unit_that_does_not_read_is_no_evidence_of_a_loss() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 0, 40, 8);
        m.begin_unread_unit(9_000, 1);
        assert_eq!(m.late_arrival(), None);
        m.end_unit();
        // nor is what its header makes of the unit after it
        m.begin_unit(360, 1);
        assert_eq!(m.late_arrival(), None);
        m.end_unit();
        m.begin_unit(440, 1);
        assert_eq!(m.late_arrival(), Some(40));
    }

    // Stop after a unit with no restart, just before the restart that can
    // confirm what the earlier delivery interval did to the advance.
    fn before_restart(config: StreamTiming, advance: u16, interval: u16) -> TimingModel {
        let mut m = TimingModel::new(config);
        let spa = config.samples_per_au as u16;
        m.begin_unit(1000, 1);
        for substream in 0..MAX_PRESENTATIONS {
            m.restart_header(substream, 1000 + spa + advance);
        }
        m.end_unit();
        m.begin_unit(1000u16.wrapping_add(interval), 1);
        m.end_unit();
        m
    }

    #[test]
    fn an_advance_underflow_requires_a_plausible_prior_advance_and_interval() {
        for fs in [48_000, 96_000] {
            let spa = (fs / 1200) as u16;
            let c = StreamTiming {
                sampling_frequency: fs,
                samples_per_au: u32::from(spa),
                ..cfg()
            };
            let limit = c.samples_per_75ms() as u16 - spa;
            for (advance, interval, underflow) in [
                (2 * spa, 3 * spa, false), // one unit less than the wait
                (2 * spa, 4 * spa, false), // exact exhaustion
                (2 * spa, 5 * spa, true),  // one unit more than the wait
                (limit - 1, limit + 2 * spa + 1, true),
                (limit, limit + 2 * spa + 1, true),
                (limit + 1, limit + 2 * spa + 2, false),
                (0, 32767, true),
                (0, 32768, false),
            ] {
                let m = before_restart(c, advance, interval);
                assert_eq!(
                    m.pending_missed_output().is_some(),
                    underflow,
                    "{fs}, {advance}, {interval}"
                );
            }
        }
    }

    #[test]
    fn only_a_forward_whole_unit_jump_at_the_same_rate_confirms_an_underflow() {
        let c = cfg();
        for (delta, change, invalid, warning) in [
            (80, false, true, false),
            (81, false, false, true),
            (32_760, false, true, false),
            (32_767, false, false, true),
            (32_768, false, false, true),
            (32_800, false, false, true),
            (80, true, false, false),
        ] {
            let mut m = before_restart(c, 0, 120);
            if change {
                m.update_config(StreamTiming {
                    peak_data_rate: c.peak_data_rate + 1,
                    ..c
                });
            }
            let output = 1120 + delta;
            m.begin_unit(output - 40, 1);
            let b = m.restart_header(0, output).branch.expect("output jump");
            assert!(b.conditions.is_valid(), "{b:?}");
            assert_eq!(b.delivery_shortfall.is_some(), invalid, "{b:?}");
            assert_eq!(b.is_valid(), !invalid, "{b:?}");
            assert_eq!(b.is_same_rate_jump(), warning, "{b:?}");
        }
    }

    #[test]
    fn the_first_restart_decides_the_unit_and_consumes_the_underflow() {
        for jumps in [
            [false, true, false, false],
            [true, false, false, false],
            [true; 4],
        ] {
            let mut m = before_restart(cfg(), 0, 120);
            m.begin_unit(1160, 1);
            let mut branch = None;
            for (substream, jumped) in jumps.into_iter().enumerate() {
                let rt = m.restart_header(substream, if jumped { 1200 } else { 1120 });
                assert_eq!(rt.output_jump, jumped);
                if substream == 0 {
                    branch = rt.branch;
                }
                assert_eq!(rt.branch, branch);
            }
            assert_eq!(
                branch.is_some_and(|b| b.delivery_shortfall.is_some()),
                jumps[0]
            );
            assert_eq!(m.invalid_branches(), usize::from(jumps[0]));
            m.end_unit();
            assert!(m.pending_missed_output().is_none());
        }
        let mut m = before_restart(cfg(), 0, 120);
        m.begin_again(cfg());
        assert!(m.pending_missed_output().is_none());
    }

    #[test]
    fn recovering_the_advance_does_not_erase_the_earlier_underflow() {
        let mut m = before_restart(cfg(), 0, 120);
        m.begin_unit(1000 + 120, 1);
        m.end_unit();
        m.begin_unit(1000 + 120, 1);
        m.end_unit();
        assert_eq!(m.prev_advance, Some(0));
        let mut again = m.clone();
        m.begin_unit(1240, 1);
        let b = m.restart_header(0, 1280).branch.expect("output jump");
        assert!(b.delivery_shortfall.is_some());
        assert!(!b.is_valid());

        // A second late unit does not replace the first.
        again.begin_unit(1000 + 240, 1);
        again.end_unit();
        assert_eq!(again.pending_missed_output().map(|late| late.unit), Some(1));
    }

    #[test]
    fn a_jump_behind_units_that_stopped_arriving_says_so() {
        for (interval, stopped, valid) in [
            // one unit more than the wait, and one unit less
            (240, true, false),
            (120, false, false),
            (3600, true, false),
            (3601, true, true),
            (32_760, true, false),
            // the wait has wrapped, and the conditions see a branch
            (32_800, true, true),
            (65_480, true, true),
        ] {
            let mut m = before_restart(cfg(), 120, interval);
            let input = 1000u16.wrapping_add(interval);
            m.begin_unit(input.wrapping_add(40), 1);
            // as much of the output is gone as of the input
            let output = input.wrapping_add(40 + 160);
            let b = m.restart_header(0, output).branch.expect("output jump");
            assert_eq!(b.output_delta, interval - 40);
            assert_eq!(b.stopped_before, stopped, "{interval}: {b:?}");
            assert_eq!(b.is_valid(), valid, "{interval}: {b:?}");
            m.end_unit();
            // told at one restart header, and not at the one after it
            m.begin_unit(input.wrapping_add(80), 1);
            let b = m
                .restart_header(0, output.wrapping_add(80))
                .branch
                .expect("output jump");
            assert!(!b.stopped_before, "{interval}: {b:?}");
        }
        // units that wait longer than 75 ms are not late, and stop from there
        for (interval, stopped) in [(3600, false), (3601, true)] {
            let mut m = before_restart(cfg(), 3600, interval);
            let input = 1040 + interval;
            m.begin_unit(input, 1);
            let b = m.restart_header(0, input + 200).branch.expect("a jump");
            assert_eq!(b.stopped_before, stopped, "{interval}: {b:?}");
        }
        // a new peak rate says that a branch may have made the unit late
        let mut m = before_restart(cfg(), 120, 240);
        m.update_config(StreamTiming {
            peak_data_rate: cfg().peak_data_rate + 1,
            ..cfg()
        });
        m.begin_unit(1280, 1);
        let b = m.restart_header(0, 1440).branch.expect("a jump");
        assert!(b.rate_change && !b.stopped_before, "{b:?}");
        // a branch that opens behind a pause has stopped at none before it
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 1160, 8);
        m.begin_unit(1000 + 5000, 1);
        let b = m.restart_header(0, 1160 + 5000).branch.expect("a jump");
        assert!(b.input_jump && !b.stopped_before, "{b:?}");
        // and neither has the one after it
        m.end_unit();
        m.begin_unit(1000 + 5040, 1);
        let b = m.restart_header(0, 1160 + 5080).branch.expect("a jump");
        assert!(!b.stopped_before, "{b:?}");
    }

    #[test]
    fn a_late_first_unit_after_a_jump_has_no_wrapped_shortfall() {
        // The unit before the restart waits 20 samples, the restart -10.
        let mut m = TimingModel::new(cfg());
        m.begin_unit(1000, 1);
        m.restart_header(0, 1040);
        m.end_unit();
        m.begin_unit(1060, 1);
        m.end_unit();
        m.begin_unit(1170, 1);
        let b = m.restart_header(0, 1160).branch.expect("output jump");
        assert_eq!(b.output_delta, 40);
        assert!(!b.is_valid(), "{b:?}");
        assert!(!b.conditions.within_75ms, "{b:?}");
        assert_eq!(b.delivery_shortfall, None);
    }

    #[test]
    fn fifo_and_75ms_values() {
        let c = cfg();
        assert_eq!(c.samples_per_75ms(), 3600);
        assert_eq!(c.fifo_duration(300), (300u32 << 8).div_ceil(0x0800));
    }

    #[test]
    fn seamless_branch_accepts_exact_delivery_capacity() {
        let c = StreamTiming {
            peak_data_rate: 13 * 128,
            ..cfg()
        };
        let spa = c.samples_per_au as u16;
        let prev_input = 1000;
        let prev_advance = 100;
        let advance = prev_advance + 16;
        // The advance grows by 16 samples, leaving 40 - 16 = 24 samples to
        // deliver the previous unit. At this rate 156 words (312 bytes) fit
        // exactly, and 157 words need 25 samples of FIFO duration.
        for (prev_words, fits) in [(156, true), (157, false)] {
            let mut m = TimingModel::new(c);
            assert!(!m.begin_unit(prev_input, prev_words));
            let first = m.restart_header(0, prev_input + spa + prev_advance);
            assert!(first.branch.is_none());
            m.end_unit();

            let input = prev_input + spa;
            assert!(!m.begin_unit(input, 100));
            let b = m
                .restart_header(0, input + spa + advance)
                .branch
                .expect("the output jump is judged");
            assert!(b.output_jump);
            assert_eq!(b.prev_advance, u32::from(prev_advance));
            assert_eq!(b.advance, u32::from(advance));
            assert_eq!(
                b.conditions,
                BranchConditions {
                    advance_step: true,
                    fifo_duration: fits,
                    within_75ms: true,
                    data_rate: fits,
                },
                "previous unit of {prev_words} words"
            );
            assert_eq!(b.is_valid(), fits);
            assert_eq!(m.valid_branch(), fits);
            m.end_unit();
            assert_eq!(m.valid_branches(), usize::from(fits));
            assert_eq!(m.invalid_branches(), usize::from(!fits));
        }
    }

    #[test]
    fn a_seamless_branch_is_recognised_when_the_conditions_hold() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        // The splice: input timing restarts far away, output timing too, but the
        // advance stays the same: a valid branch.
        let advance_before = 4000u16.wrapping_sub(40).wrapping_sub(1000);
        let new_input = 30000u16;
        let new_output = new_input.wrapping_add(40).wrapping_add(advance_before);
        assert!(m.begin_unit(new_input, 300));
        let r = m.restart_header(0, new_output);
        assert!(r.output_jump);
        let b = r.branch.expect("judged");
        assert!(b.input_jump && b.output_jump);
        assert_eq!(b.advance, b.prev_advance);
        assert!(b.is_valid(), "{:?}", b.conditions);
        assert!(m.valid_branch());
        m.end_unit();
        // continues normally afterwards
        run_continuous(
            &mut m,
            new_input.wrapping_add(40),
            new_output.wrapping_add(40),
            10,
        );
        assert_eq!(m.valid_branches(), 1);
        assert_eq!(m.invalid_branches(), 0);
    }

    /// Every substream restarts at a splice and the lossless check word of each
    /// spans it, so the branch is a property of the access unit. It used to
    /// reach the one restart header it was judged at, and the decoder skips the
    /// check word only where the branch is (`Decoder::restart_header`), so the
    /// other substreams compared a check word across the splice. Which substream
    /// that was depends on the presentation being decoded, which is how
    /// presentations 0 and 2 of title-214 skipped the check at access unit 54205
    /// where 1 and 3 failed it.
    #[test]
    fn the_branch_reaches_every_restart_header_of_the_unit() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        let advance_before = 4000u16.wrapping_sub(40).wrapping_sub(1000);
        let new_input = 30000u16;
        let new_output = new_input.wrapping_add(40).wrapping_add(advance_before);
        assert!(m.begin_unit(new_input, 300));
        let first = m.restart_header(0, new_output);
        assert!(first.branch.is_some_and(|b| b.is_valid()));
        for substream in 1..4 {
            let r = m.restart_header(substream, new_output);
            assert!(
                r.branch.is_some_and(|b| b.is_valid()),
                "substream {substream} did not hear about the branch"
            );
        }
        m.end_unit();
        assert_eq!(m.valid_branches(), 1, "the branch is judged once");
        assert_eq!(m.invalid_branches(), 0);
    }

    /// A splice need not move either clock. The second branch of title-214
    /// changes the peak data rate its major sync declares, 1889 to 2560, and
    /// `truehdd` calls that access unit a valid seamless branch; this model saw
    /// nothing there, because it judged a branch on a clock jump alone, and the
    /// lossless check words of that unit were compared across the splice.
    ///
    /// The rate is the stream's own signal and it is rare: of the 23 TrueHD
    /// clips of the corpus, 21 never change it, and the two that do are the
    /// spliced titles. The condition on the data rate is measured against the
    /// rate in force before the new major sync, which is what this module's
    /// documentation says and what the bytes of the previous access unit were
    /// carried at; the two differ only here, at a rate change.
    #[test]
    fn a_peak_data_rate_change_is_a_branch_even_when_neither_clock_jumps() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);

        // the next access unit carries a major sync declaring a lower rate: low
        // enough that the previous unit's words would not fit under it, so the
        // data-rate condition holds only when it is measured against the rate
        // those words were carried at
        let mut next = cfg();
        next.peak_data_rate = 0x0400;
        m.update_config(next);
        let input = 1000u16.wrapping_add(16 * 40);
        let output = 4000u16.wrapping_add(16 * 40);
        assert!(!m.begin_unit(input, 300), "the input timing does not jump");

        let r = m.restart_header(0, output);
        assert!(!r.output_jump, "the output timing does not jump");
        let b = r.branch.expect("a peak data rate change is judged");
        assert!(b.rate_change, "the branch says what made it one");
        assert!(!b.input_jump && !b.output_jump);
        assert!(
            b.conditions.data_rate,
            "the previous unit's words fit under the rate they were carried at"
        );
        assert!(b.is_valid(), "{:?}", b.conditions);

        // and, being a property of the access unit, it reaches every substream
        for substream in 1..4 {
            assert!(
                m.restart_header(substream, output).branch.is_some(),
                "substream {substream} did not hear about the branch"
            );
        }
        m.end_unit();
        assert_eq!(m.valid_branches(), 1, "judged once");
        assert_eq!(m.peak_rate_changes, 1);
    }

    #[test]
    fn a_branch_is_judged_against_the_unit_before_it_not_the_last_restart() {
        // The advance drifts between restart headers in a variable-rate stream,
        // and a branch has to be judged against the advance of the unit just
        // before it -- not the one the last restart header measured, which can
        // be up to 128 units old.
        //
        // Every other test here feeds a stream whose input and output clocks
        // both move by exactly one access unit, so the advance never changes
        // and the two readings coincide: the fixture shared the assumption the
        // code made, and none of them could see this. title-115,
        // International Cut, PROPER: eight branches, all valid to truehdd;
        // oadec called two invalid, having judged them against advances of 376
        // and 14 where the buffer actually stood near 1 800.
        let mut m = TimingModel::new(cfg());
        let mut input = 1000u16;
        // a restart at unit 0 measures an advance of 100 ...
        assert!(!m.begin_unit(input, 100));
        let first = m.restart_header(0, input.wrapping_add(40).wrapping_add(100));
        assert!(first.branch.is_none());
        m.end_unit();
        // ... then seven units arrive faster than real time, 30 samples apart
        // rather than 40, with no restart header: the buffer fills and the
        // advance grows by 10 a unit, to 170
        for k in 1..8 {
            input = input.wrapping_add(30);
            assert!(!m.begin_unit(input, 100), "no input jump at unit {k}");
            m.end_unit();
        }
        // A branch at unit 8 lands at an advance of 160: a fall from 170, the
        // shape of every seamless branch -- but a rise from the stale 100.
        input = input.wrapping_add(30);
        m.begin_unit(input, 100);
        let r = m.restart_header(0, input.wrapping_add(40).wrapping_add(160));
        let b = r.branch.expect("an output jump is judged");
        assert_eq!(
            b.prev_advance, 170,
            "judged against the unit before it, not the last restart"
        );
        assert_eq!(b.advance, 160);
        assert!(b.conditions.advance_step, "{:?}", b.conditions);
        assert!(b.is_valid(), "{:?}", b.conditions);
        m.end_unit();
        assert_eq!(m.invalid_branches(), 0);
    }

    #[test]
    fn an_advance_that_grows_too_much_is_not_a_valid_branch() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        let advance_before = 4000u16.wrapping_sub(40).wrapping_sub(1000);
        let new_input = 30000u16;
        // advance grows by a whole access unit: more than 3/4 of one
        let new_output = new_input
            .wrapping_add(40)
            .wrapping_add(advance_before)
            .wrapping_add(40);
        m.begin_unit(new_input, 300);
        let r = m.restart_header(0, new_output);
        let b = r.branch.expect("judged");
        assert!(!b.conditions.advance_step);
        assert!(!b.is_valid());
        assert!(!m.valid_branch());
        m.end_unit();
        assert_eq!(m.invalid_branches(), 1);
    }

    /// Both clocks jump forward together and the advance grows by one unit:
    /// the unit before the jump would have to be delivered in no time (an
    /// interval of 0), so the branch is invalid. It used to be reported as
    /// failing all four conditions; each is now judged on its own, and the
    /// advance is within 75 ms.
    #[test]
    fn an_interval_of_zero_fails_the_data_rate_and_says_what_else_holds() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        let advance_before = 4000u16.wrapping_sub(40).wrapping_sub(1000);
        let last_input = 1000u16.wrapping_add(15 * 40);
        let new_input = last_input.wrapping_add(8616);
        let new_output = new_input
            .wrapping_add(40)
            .wrapping_add(advance_before)
            .wrapping_add(40);
        assert!(m.begin_unit(new_input, 300), "the input timing jumps");
        let b = m.restart_header(0, new_output).branch.expect("judged");
        assert!(b.input_jump && b.output_jump);
        assert_eq!(b.advance, b.prev_advance + 40);
        assert_eq!(
            b.conditions,
            BranchConditions {
                advance_step: false,
                fifo_duration: false,
                within_75ms: true,
                data_rate: false,
            }
        );
        assert!(!b.is_valid());
        assert!(!m.valid_branch());
        assert_eq!(m.unit_gap(), Some(8616), "both clocks move on 8616 samples");
        m.end_unit();
        assert_eq!((m.valid_branches(), m.invalid_branches()), (0, 1));
        assert_eq!(m.unit_gap(), Some(8616), "named until the next unit begins");
        assert!(!m.begin_unit(new_input.wrapping_add(40), 300));
        assert_eq!(m.unit_gap(), None);
    }

    /// The model after 16 continuous units and one more whose input timing
    /// is `interval` samples after the last one's and whose restart header's
    /// output timing is `delta` samples past the time the units before imply.
    fn jumped(interval: u16, delta: u16) -> TimingModel {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        let implied = 4000u16.wrapping_add(16 * 40);
        m.begin_unit(1000u16.wrapping_add(15 * 40).wrapping_add(interval), 300);
        let r = m.restart_header(0, implied.wrapping_add(delta));
        assert_eq!(r.output_delta, Some(delta));
        m
    }

    /// A gap needs both clocks to move on: the input one by more than 75 ms
    /// (3600 samples at 48 kHz), each by less than half its period, the
    /// output one forward. It is named at a jump that is not a valid branch
    /// alone: every jump below but the one said valid is invalid (its
    /// advance moves on by more than three quarters of a unit).
    #[test]
    fn a_gap_is_both_clocks_moving_on() {
        let lim = cfg().samples_per_75ms() as u16;
        assert!(!jumped(lim + 1, 1).valid_branch());
        assert_eq!(jumped(lim + 1, 1).unit_gap(), Some(1));
        assert_eq!(jumped(0x7FFF, 1).unit_gap(), Some(1));
        assert_eq!(jumped(0x8000, 1).unit_gap(), None, "input back");
        let m = jumped(0x9000, 100);
        assert!(!m.valid_branch());
        assert_eq!(m.unit_gap(), None, "the input clock went back");
        assert_eq!(
            jumped(lim + 1, 0).unit_gap(),
            None,
            "the output clock ran on"
        );
        assert_eq!(jumped(lim, 500).unit_gap(), None, "input within 75 ms");
        assert_eq!(jumped(40, 43).unit_gap(), None, "the input clock ran on");
        assert_eq!(jumped(lim + 1, 0x7FFF).unit_gap(), Some(0x7FFF));
        assert_eq!(jumped(lim + 1, 0x8000).unit_gap(), None, "output back");
        assert_eq!(jumped(9000, 0xF000).unit_gap(), None, "output back");
        // a seamless branch whose clocks both read 28 360 samples on, the
        // advance kept: valid, and no gap, as both may have gone back
        // 37 176 samples together, which reads the same in 16 bits
        let m = jumped(28_400, 28_360);
        assert!(m.valid_branch());
        assert_eq!(m.unit_gap(), None);
        // no jump judged, no gap: the output jumps forward at a unit whose
        // input timing ran on and no restart header follows a jump
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 16);
        assert_eq!(m.unit_gap(), None);
    }

    /// The conditions an interval of 0 reports changed, the judgement did not:
    /// at every advance before the jump, those that wrap past 65 535 among
    /// them (where the advance after it is small and the other three
    /// conditions hold), the branch is invalid, as it was when all four were
    /// reported failed. What changed reaches the report alone: the message of
    /// `timing.invalid_branch` and the four fields of a branch in `--json`.
    #[test]
    fn an_interval_of_zero_is_invalid_at_every_advance() {
        let c = cfg();
        let spa = c.samples_per_au as u16;
        let mut other_three_held = 0;
        for prev_advance in 0..=u16::MAX {
            let mut m = TimingModel::new(c);
            let input = 1000u16;
            m.begin_unit(input, 300);
            m.restart_header(0, input.wrapping_add(spa).wrapping_add(prev_advance));
            m.end_unit();
            let next = input.wrapping_add(spa);
            m.begin_unit(next, 300);
            // the output time a frame on, less 40 samples: the advance grows
            // by a unit, the input interval it implies is 0
            let output = next
                .wrapping_add(spa)
                .wrapping_add(prev_advance)
                .wrapping_add(spa);
            let b = m
                .restart_header(0, output)
                .branch
                .expect("an output jump is judged");
            assert_eq!(b.prev_advance, u32::from(prev_advance));
            let k = b.conditions;
            assert!(!k.data_rate, "advance {prev_advance}");
            assert!(!b.is_valid(), "advance {prev_advance}");
            assert!(!m.valid_branch(), "advance {prev_advance}");
            if k.advance_step && k.fifo_duration && k.within_75ms {
                other_three_held += 1;
            }
            m.end_unit();
            assert_eq!(m.invalid_branches(), 1, "advance {prev_advance}");
        }
        assert!(other_three_held > 0, "the wrap past 65 535 was reached");
    }

    #[test]
    fn repeated_output_timing_flags_a_duplicate_candidate() {
        let mut m = TimingModel::new(cfg());
        run_continuous(&mut m, 1000, 4000, 8);
        // the next unit repeats the previous restart header's output timing
        m.begin_unit(1000 + 8 * 40, 300);
        let r = m.restart_header(0, 4000);
        assert!(r.duplicate_timing);
        assert!(r.output_jump);
        m.end_unit();
    }

    /// What a pass reads of a jump at its unit, and of the two last, holds
    /// past the jumps the model keeps, and across a change it follows
    /// (round 8, P2): the jump of the unit just ended, the units of the last
    /// two jumps, and the counts.
    #[test]
    fn the_last_jumps_are_known_past_those_kept() {
        let c = cfg();
        let spa = c.samples_per_au as u16;
        let mut m = TimingModel::new(c);
        run_continuous(&mut m, 1000, 4000, 8);
        let advance = 4000u16.wrapping_sub(spa).wrapping_sub(1000);
        let mut input = 1000u16.wrapping_add(7 * spa);
        let jumps = TimingModel::KEPT_BRANCHES as u64 + 6;
        let mut units = Vec::new();
        for _ in 0..jumps {
            input = input.wrapping_add(20_000);
            assert!(m.begin_unit(input, 300));
            assert_eq!(m.unit_branch(), None, "nothing judged yet in the unit");
            m.restart_header(0, input.wrapping_add(spa).wrapping_add(advance));
            m.end_unit();
            let b = m.unit_branch().expect("the jump of the unit just ended");
            assert_eq!(b.unit, m.units() - 1);
            units.push(b.unit);
        }
        let last_two: Vec<u64> = units.iter().rev().take(2).copied().collect();
        assert_eq!(m.recent_branch_units().collect::<Vec<_>>(), last_two);
        assert_eq!(m.branches.len(), TimingModel::KEPT_BRANCHES);
        m.begin_again(c);
        assert_eq!(m.valid_branches() as u64, jumps, "counted across a change");
        assert_eq!(m.recent_branch_units().collect::<Vec<_>>(), last_two);
        assert_eq!(m.branches.len(), TimingModel::KEPT_BRANCHES);
    }

    /// Ten thousand timing jumps, every other one a valid seamless branch,
    /// are counted exactly, and the model keeps the first
    /// [`TimingModel::KEPT_BRANCHES`] of them in order: the counts are what
    /// `verify` reports and the first branches what it lists. The model kept
    /// every branch, and the counts were made by walking the list at every
    /// access unit of every presentation decoded (round 8, P2).
    ///
    /// Each jump moves the input clock far ahead. An even one grows the
    /// advance by a whole access unit, which fails all four conditions as
    /// the one branch of THD-T1 does; an odd one falls back to the advance
    /// before it, which meets them.
    #[test]
    fn the_timing_model_keeps_counts_not_every_branch() {
        let jumps = 10_000u64;
        let c = cfg();
        let spa = c.samples_per_au as u16;
        let mut m = TimingModel::new(c);
        run_continuous(&mut m, 1000, 4000, 8);
        let advance = 4000u16.wrapping_sub(spa).wrapping_sub(1000);
        let mut input = 1000u16.wrapping_add(7 * spa);
        for k in 0..jumps {
            input = input.wrapping_add(20_000);
            let grown = k % 2 == 0;
            let output = input
                .wrapping_add(spa)
                .wrapping_add(advance)
                .wrapping_add(if grown { spa } else { 0 });
            assert!(m.begin_unit(input, 300), "jump {k}: the input timing jumps");
            let b = m.restart_header(0, output).branch.expect("judged");
            assert_eq!(b.is_valid(), !grown, "jump {k}: {:?}", b.conditions);
            m.end_unit();
        }
        assert_eq!(m.valid_branches() as u64, jumps / 2);
        assert_eq!(m.invalid_branches() as u64, jumps / 2);
        assert!(
            m.branches.len() <= TimingModel::KEPT_BRANCHES,
            "{jumps} jumps kept {} branches; the bound is {}",
            m.branches.len(),
            TimingModel::KEPT_BRANCHES
        );
        let units: Vec<u64> = m.branches.iter().map(|b| b.unit).collect();
        let first: Vec<u64> = (8..8 + TimingModel::KEPT_BRANCHES as u64).collect();
        assert_eq!(units, first, "the first branches, in order");
    }
}
