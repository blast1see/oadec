//! What the timestamps of a file say beside the sound of its track.
//!
//! The reader of the file tells of each block where it begins in the track
//! and when it is to be heard. Here that is held against the units of the
//! sound: a stamp is of the unit that begins at the first byte of its block,
//! and the units before it say how much sound there was up to it. Where the
//! two part by more than the step the timestamps are written in, there is a
//! gap or an overlap; what they part by little by little is drift.
//!
//! The units are found as the decoder finds them, one after another from the
//! bytes of the track alone, so nothing here depends on who decodes them, on
//! how many threads, or in what pieces the file is read.

use std::collections::VecDeque;

use oadec_truehd::{AuHeader, MAX_PRESENTATIONS, MajorSync};
use serde_json::{Value, json};

/// The steps that are kept one by one; all are counted.
const STEPS: usize = 256;
/// The stamps that may wait for the unit that begins at them. A block begins
/// with one, so that one waits at a time.
const WAITING: usize = 32;
/// The most bytes of a unit that say whether it is one: its header, the
/// longest major sync, and the directory.
const HEAD: usize = 4 + SYNC + 4 * MAX_PRESENTATIONS;
/// The longest major sync, and what is there of one before it is parsed.
const SYNC: usize = 60;
const PROBE: usize = 64;
/// How many bytes are held at most to find a unit in.
const HELD: usize = 256;

const SECOND: u64 = 1_000_000_000;

/// The timestamp of a block of the track.
#[derive(Debug, Clone, Copy)]
pub(super) struct Mark {
    /// Where the block begins in the track, and in the file.
    pub track_offset: u64,
    pub offset: u64,
    /// `None` for one beyond three centuries as well.
    pub timestamp_ns: Option<i64>,
    /// Its frames, of which the first has the timestamp.
    pub frames: u64,
}

/// A place where the timestamps leave the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Step {
    /// The first byte of the track behind it.
    pub track_offset: u64,
    /// The block that byte is in, in the file.
    pub offset: u64,
    /// The timestamp of that block.
    pub timestamp_ns: i64,
    /// How much sound the track has before it.
    pub sound_ns: i64,
    /// By how much the timestamp is later than the sound leads to, which is
    /// a gap, or, below 0, earlier: an overlap. As exact as the timestamps.
    pub length_ns: i64,
}

/// Why the timestamps are not held against the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unmeasured {
    /// No block with a timestamp was read.
    NoTimestamp,
    /// The frames are not looked into, and the file does not say how long
    /// they are.
    NoDuration,
    /// No block with a timestamp begins where a unit of the sound does.
    NoUnit,
    /// More blocks than can wait for a unit of the sound went by without one.
    Waiting,
}

impl std::fmt::Display for Unmeasured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoTimestamp => "no block with a timestamp was read",
            Self::NoDuration => "the file does not say how long a frame of the track is",
            Self::NoUnit => "no block with a timestamp begins where a unit of the sound does",
            Self::Waiting => {
                "more blocks than can wait for a unit of the sound went by without one"
            }
        })
    }
}

/// The time the sound of a track takes, up to a unit of it.
#[derive(Debug, Default)]
struct Sound {
    /// Before the samples counted here, which are of one rate and less than a
    /// second.
    before: i64,
    samples: u64,
    rate: u64,
}

impl Sound {
    /// A unit of `samples` at `rate` per second, which is not 0.
    fn add(&mut self, samples: u64, rate: u64) {
        if rate != self.rate {
            self.before = self.ns();
            (self.samples, self.rate) = (0, rate);
        }
        self.samples = self.samples.saturating_add(samples);
        if self.samples >= rate {
            let whole = (self.samples / rate).saturating_mul(SECOND);
            self.before = self.before.saturating_add_unsigned(whole);
            self.samples %= rate;
        }
    }

    /// Rounded here, and never summed up from what was rounded.
    fn ns(&self) -> i64 {
        let part = (self.samples * SECOND).checked_div(self.rate);
        self.before.saturating_add_unsigned(part.unwrap_or(0))
    }
}

/// The timestamps of a track beside its sound, as far as it was read.
#[derive(Debug)]
pub(super) struct Stamps {
    units: Units,
    line: Line,
}

impl Stamps {
    /// Of a TrueHD or MLP track, whose units are followed.
    pub fn of_truehd() -> Self {
        Self::new(Units::TrueHd(TrueHd::default()))
    }

    /// Of a track whose frames last what the file says, where it does.
    pub fn of_frames(duration_ns: Option<u64>) -> Self {
        let mut stamps = Self::new(Units::Stated {
            duration_ns: duration_ns.unwrap_or(0),
            at: 0,
        });
        if duration_ns.is_none_or(|ns| ns == 0) {
            stamps.line.unmeasured = Some(Unmeasured::NoDuration);
        }
        stamps
    }

    fn new(units: Units) -> Self {
        Self {
            units,
            line: Line::default(),
        }
    }

    /// The step the timestamps of the track are written in.
    pub fn count_in(&mut self, tick_ns: u64) {
        self.line.found.tick_ns = tick_ns;
        self.line.tick = i64::try_from(tick_ns).unwrap_or(i64::MAX);
    }

    /// A block begins behind the bytes read so far.
    pub fn mark(&mut self, mark: Mark) {
        self.line.mark(mark);
    }

    /// The next bytes of the track.
    pub fn read(&mut self, bytes: &[u8]) {
        match &mut self.units {
            _ if bytes.is_empty() => {}
            Units::TrueHd(units) => units.read(bytes, &mut self.line),
            Units::Stated { duration_ns, at } => {
                // a block without a byte has no sound, and gives way to the
                // next at its place
                if let Some(frames) = self.line.begin(*at) {
                    let duration = frames.saturating_mul(*duration_ns);
                    self.line.sound.add(duration, SECOND);
                }
                *at += bytes.len() as u64;
            }
        }
    }

    /// What was found, up to here.
    pub fn found(&self) -> Timestamps {
        let line = &self.line;
        let mut found = line.found.clone();
        found.sound_ns = line.sound.ns();
        found.basis = match self.units {
            Units::TrueHd(_) => "units",
            Units::Stated { .. } => "default_duration",
        };
        found.why_not = match line.unmeasured {
            _ if found.first_ns.is_none() => Some(Unmeasured::NoTimestamp),
            None if found.blocks == 0 => Some(Unmeasured::NoUnit),
            why => why,
        };
        if let Some((step, _)) = line.left {
            found.step(step);
        }
        let last = line.left.map_or(line.at, |(_, at)| Some(at));
        found.drift_ns = match (found.why_not, line.first, last) {
            (None, Some(first), Some(last)) => Some(
                last.saturating_sub(first)
                    .saturating_sub(found.gaps_ns)
                    .saturating_add(found.overlaps_ns),
            ),
            _ => None,
        };
        found
    }
}

/// Where the timestamps lie beside the sound.
#[derive(Debug, Default)]
struct Line {
    sound: Sound,
    marks: VecDeque<Mark>,
    /// Timestamp less sound: at the first stamp, and at the last one that
    /// goes on from the one before it.
    first: Option<i64>,
    at: Option<i64>,
    /// A stamp that left the line, and where it lies; what follows it says
    /// whether the sound did or the stamp alone.
    left: Option<(Step, i64)>,
    tick: i64,
    unmeasured: Option<Unmeasured>,
    found: Timestamps,
}

impl Line {
    fn mark(&mut self, mark: Mark) {
        if self.found.first_ns.is_none() {
            self.found.first_ns = mark.timestamp_ns;
        }
        self.found.last_ns = mark.timestamp_ns.or(self.found.last_ns);
        if self.marks.back().map(|of| of.track_offset) == Some(mark.track_offset) {
            self.marks.pop_back();
        } else if self.marks.len() == WAITING {
            self.unmeasured.get_or_insert(Unmeasured::Waiting);
            self.marks.pop_front();
        }
        self.marks.push_back(mark);
    }

    /// The marks before the byte `at` of the track, where no unit begins.
    fn pass(&mut self, at: u64) {
        while self.marks.front().is_some_and(|of| of.track_offset < at) {
            self.marks.pop_front();
            self.found.unmatched += 1;
        }
    }

    /// A unit begins at the byte `at` of the track. The frames of the block
    /// that begins with it.
    fn begin(&mut self, at: u64) -> Option<u64> {
        self.pass(at);
        let mark = self.marks.front().copied()?;
        if mark.track_offset != at {
            return None;
        }
        self.marks.pop_front();
        self.found.derived += mark.frames.saturating_sub(1);
        if let Some(timestamp_ns) = mark.timestamp_ns {
            self.found.blocks += 1;
            if self.unmeasured.is_none() {
                self.stamp(mark, timestamp_ns);
            }
        }
        Some(mark.frames)
    }

    fn stamp(&mut self, mark: Mark, timestamp_ns: i64) {
        let tick = self.tick;
        let sound_ns = self.sound.ns();
        let here = timestamp_ns.saturating_sub(sound_ns);
        let mut line = *self.at.get_or_insert(here);
        self.first.get_or_insert(here);
        let on = |line: i64| here.saturating_sub(line).saturating_abs() <= tick;
        if let Some((step, at)) = self.left.take() {
            if on(line) {
                self.found.stray += 1;
            } else {
                self.found.step(step);
                line = at;
            }
        }
        if on(line) {
            line = here;
        } else {
            let step = Step {
                track_offset: mark.track_offset,
                offset: mark.offset,
                timestamp_ns,
                sound_ns,
                length_ns: here.saturating_sub(line),
            };
            self.left = Some((step, here));
        }
        self.at = Some(line);
    }
}

/// How the units of a track are found.
#[derive(Debug)]
enum Units {
    TrueHd(TrueHd),
    /// They are not: a block has frames of the duration the file states, and
    /// `at` is the byte of the track that is next.
    Stated {
        duration_ns: u64,
        at: u64,
    },
}

/// Follows the access units of a TrueHD or MLP stream, by the rules of
/// [`oadec_truehd::Extractor`]: from the first major sync that verifies by
/// the length of each unit, and from the next one where a header is wrong.
/// It copies no unit, and keeps the head of one that has not all arrived.
#[derive(Debug, Default)]
struct TrueHd {
    /// The byte of the track that is next: `held` begins with it.
    at: u64,
    held: Vec<u8>,
    /// How much of the unit begun is still to come.
    left: u64,
    /// The sync pattern of the stream.
    format: Option<u32>,
    /// Lost, and looking for a major sync.
    lost: bool,
    substreams: u8,
    samples: u64,
    rate: u64,
}

impl TrueHd {
    fn read(&mut self, mut bytes: &[u8], line: &mut Line) {
        while !bytes.is_empty() {
            if self.left > 0 {
                let n = self.left.min(bytes.len() as u64) as usize;
                bytes = &bytes[n..];
                self.go(n, line);
            } else if self.held.is_empty() {
                let mut n = self.settle(bytes, line);
                if n == 0 {
                    n = bytes.len().min(HELD);
                    self.held.extend_from_slice(&bytes[..n]);
                }
                bytes = &bytes[n..];
            } else {
                let n = bytes.len().min(HELD - self.held.len());
                self.held.extend_from_slice(&bytes[..n]);
                bytes = &bytes[n..];
                let held = std::mem::take(&mut self.held);
                let mut rest = &held[..];
                while !rest.is_empty() {
                    match self.settle(rest, line) {
                        0 => break,
                        n => rest = &rest[n..],
                    }
                }
                self.held = rest.to_vec();
            }
        }
    }

    /// Goes over `n` bytes of the unit begun.
    fn go(&mut self, n: usize, line: &mut Line) {
        self.at += n as u64;
        self.left -= n as u64;
        if self.left == 0 {
            line.sound.add(self.samples, self.rate);
        }
    }

    /// Goes over `n` bytes that are in no unit.
    fn skip(&mut self, n: usize, line: &mut Line) -> usize {
        self.at += n as u64;
        line.pass(self.at);
        n
    }

    /// Reads what `bytes`, the next ones, begin with; how many of them are
    /// done with, and 0 where it takes more to tell.
    fn settle(&mut self, bytes: &[u8], line: &mut Line) -> usize {
        if self.format.is_none() || self.lost {
            return self.seek(bytes, line);
        }
        let Some(len) = AuHeader::parse(bytes).ok().map(|of| of.length_bytes()) else {
            return 0;
        };
        if len >= 4 && bytes.len() < len.min(HEAD) {
            return 0;
        }
        if len < 4 || !self.is_unit(&bytes[..len.min(HEAD)]) {
            self.lost = true;
            return self.skip(1, line);
        }
        line.begin(self.at);
        let n = len.min(bytes.len());
        self.left = len as u64;
        self.go(n, line);
        n
    }

    /// Whether a unit begins with `head`, whose major sync, where it has one,
    /// is what the units behind it go by.
    fn is_unit(&mut self, head: &[u8]) -> bool {
        let mut at = 4;
        let pattern = MajorSync::pattern_at(&head[4..]);
        if pattern.is_some() && pattern == self.format {
            match self.sync(&head[4..]) {
                Some(len) => at += len,
                None => return false,
            }
        }
        let directory = at;
        for _ in 0..self.substreams {
            let Some(first) = head.get(at) else {
                return false;
            };
            at += if first & 0x80 != 0 { 4 } else { 2 };
        }
        let Some(directory) = head.get(directory..at) else {
            return false;
        };
        let parity = oadec_bits::xor_bytes(&head[..4]) ^ oadec_bits::xor_bytes(directory);
        oadec_bits::fold_nibble(parity) == 0xF
    }

    /// Takes over the major sync `bytes` begin with, if it can be relied on;
    /// its length.
    fn sync(&mut self, bytes: &[u8]) -> Option<usize> {
        let sync = MajorSync::parse(bytes).ok().filter(|of| of.crc_ok)?;
        if !(1..=MAX_PRESENTATIONS).contains(&usize::from(sync.substreams)) {
            return None;
        }
        self.substreams = sync.substreams;
        self.samples = u64::from(sync.samples_per_au()?);
        self.rate = u64::from(sync.sampling_frequency()?);
        Some(sync.len_bytes)
    }

    /// Looks for a major sync, four bytes into its unit.
    fn seek(&mut self, bytes: &[u8], line: &mut Line) -> usize {
        let found = bytes
            .windows(4)
            .enumerate()
            .find_map(|(k, four)| Some((k, MajorSync::pattern_at(four)?)));
        let Some((k, pattern)) = found else {
            // the last ones can be the beginning of it
            return self.skip(bytes.len().saturating_sub(7), line);
        };
        let foreign = self.format.is_some_and(|format| format != pattern);
        if k < 4 || foreign {
            return self.skip(k + 1, line);
        }
        if bytes.len() - k < PROBE {
            return self.skip(k - 4, line);
        }
        if self.sync(&bytes[k..]).is_none() {
            return self.skip(k + 1, line);
        }
        self.format = Some(pattern);
        self.lost = false;
        match self.skip(k - 4, line) {
            0 => self.settle(bytes, line),
            n => n,
        }
    }
}

/// What the timestamps of a file say of the sound of its track.
///
/// They change nothing about what is decoded, and what is found here is no
/// fault of the stream. The file is told where the sound lies beside the
/// picture by them alone: the picture itself is not looked at.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Timestamps {
    /// The first and the last timestamp, with the delay of the codec the file
    /// states taken off: when the sound begins, and when its last block does.
    pub first_ns: Option<i64>,
    /// See [`Self::first_ns`].
    pub last_ns: Option<i64>,
    /// The step they are written in. What they part from the sound by no
    /// more than this from one to the next is rounding.
    pub tick_ns: u64,
    /// How much sound was read.
    pub sound_ns: i64,
    /// What that is counted by: `units` of the stream, or the
    /// `default_duration` the file states for a frame.
    pub basis: &'static str,
    /// Why the timestamps could not be held against the sound; the fields
    /// below then say nothing.
    pub why_not: Option<Unmeasured>,
    /// The blocks whose timestamp was held against the sound.
    pub blocks: u64,
    /// The frames laced behind the first of their block, whose time only
    /// follows from it.
    pub derived: u64,
    /// The blocks that begin where no unit of the sound does.
    pub unmatched: u64,
    /// Where the timestamps leave more time than there is sound, and how much
    /// in all.
    pub gaps: u64,
    /// See [`Self::gaps`].
    pub gaps_ns: i64,
    /// Where they leave less, and how much in all.
    pub overlaps: u64,
    /// See [`Self::overlaps`].
    pub overlaps_ns: i64,
    /// The first of the gaps and overlaps, in the order of the track.
    pub steps: Vec<Step>,
    /// Single timestamps out of line, where the one behind is in line again.
    pub stray: u64,
    /// By how much the timestamps ran away from the sound beside the gaps and
    /// overlaps; above 0 they are the slower ones.
    pub drift_ns: Option<i64>,
}

impl Timestamps {
    fn step(&mut self, step: Step) {
        if step.length_ns > 0 {
            self.gaps += 1;
            self.gaps_ns = self.gaps_ns.saturating_add(step.length_ns);
        } else {
            self.overlaps += 1;
            self.overlaps_ns = self.overlaps_ns.saturating_sub(step.length_ns);
        }
        if self.steps.len() < STEPS {
            self.steps.push(step);
        }
    }

    /// Whether the drift is more than rounding makes: each stretch between
    /// two steps may be off by one tick.
    #[must_use]
    pub fn drifts(&self) -> bool {
        let stretches = self.gaps + self.overlaps + 1;
        self.drift_ns
            .is_some_and(|ns| ns.unsigned_abs() > stretches.saturating_mul(self.tick_ns))
    }

    /// The lines a run says of them: none where the sound begins with the
    /// file and goes on as they say.
    pub(super) fn said(&self) -> Vec<String> {
        let mut said = Vec::new();
        let Some(first) = self.first_ns else {
            return said;
        };
        if first.unsigned_abs() > self.tick_ns {
            said.push(format!(
                "timestamps: the sound begins at {} of the file",
                seconds(first)
            ));
        }
        if let Some(why) = self.why_not {
            // that a file leaves a duration out is no trouble with it
            if why != Unmeasured::NoDuration {
                said.push(format!(
                    "timestamps: not held against the sound, since {why}"
                ));
            }
            return said;
        }
        for (count, ns, what, gap) in [
            (self.gaps, self.gaps_ns, "gap", true),
            (self.overlaps, self.overlaps_ns, "overlap", false),
        ] {
            if count == 0 {
                continue;
            }
            let many = if count == 1 { "" } else { "s" };
            let mut line = format!(
                "timestamps: {count} {what}{many} in the sound, {} in all",
                seconds(ns)
            );
            if let Some(step) = self.steps.iter().find(|of| (of.length_ns > 0) == gap) {
                line.push_str(&format!(
                    "; the first before {} of the file, at byte {}",
                    seconds(step.timestamp_ns),
                    step.offset
                ));
            }
            said.push(line);
        }
        if let (true, Some(drift)) = (self.drifts(), self.drift_ns) {
            said.push(format!(
                "timestamps: they run {} {} than the sound over {} of it",
                seconds(drift.saturating_abs()),
                if drift > 0 { "longer" } else { "shorter" },
                seconds(self.sound_ns)
            ));
        }
        said
    }

    /// The `timestamps` of a report.
    pub(super) fn to_json(&self) -> Value {
        let measured = self.why_not.is_none();
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|step| {
                json!({
                    "track_offset": step.track_offset,
                    "offset": step.offset,
                    "timestamp_ns": step.timestamp_ns,
                    "sound_ns": step.sound_ns,
                    "length_ns": step.length_ns,
                })
            })
            .collect();
        json!({
            "first_ns": self.first_ns,
            "last_ns": self.last_ns,
            "tick_ns": self.tick_ns,
            "sound_ns": measured.then_some(self.sound_ns),
            "basis": self.basis,
            "why_not": self.why_not.map(|why| why.to_string()),
            "blocks": self.blocks,
            "derived_frames": self.derived,
            "unmatched_blocks": self.unmatched,
            "gaps": self.gaps,
            "gaps_ns": self.gaps_ns,
            "overlaps": self.overlaps,
            "overlaps_ns": self.overlaps_ns,
            "steps": steps,
            "stray_timestamps": self.stray,
            "drift_ns": self.drift_ns,
            "drifts": self.drifts(),
        })
    }
}

/// `ns` in seconds, to the millisecond timestamps commonly have.
fn seconds(ns: i64) -> String {
    format!("{:.3} s", ns as f64 / SECOND as f64)
}

#[cfg(test)]
mod tests;
