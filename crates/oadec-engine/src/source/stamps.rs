//! What the timestamps of a file say beside the sound of its track.
//!
//! The reader of the file tells of each block where it begins in the track
//! and when it is to be heard. Here that is held against the units of the
//! sound: a stamp is of the unit that begins at the first byte of its block,
//! and the units before it say how much sound there was up to it. Where the
//! two part by more than the step the timestamps are written in, there is a
//! gap or an overlap; what they part by little by little is drift.
//!
//! The units are found by what finds them for the decoder, one after another
//! from the bytes of the track alone, so nothing here depends on who decodes
//! them, on how many threads, or in what pieces the file is read.

use std::collections::VecDeque;

use oadec_eac3::{StreamType, find_sync};
use oadec_truehd::extract::{ExtractStats, Framer, Window};
use serde_json::{Value, json};

use crate::eac3::{READ_BYTES, Split, Splitter};

/// The steps that are kept one by one; all are counted.
const STEPS: usize = 256;
/// The stamps that may wait until it is known whether a unit begins at them.
const WAITING: usize = 32;
/// More bytes than the longest unit has.
const UNIT: usize = 1 << 13;
/// The same of blocks that begin like a syncframe, and of those in an access
/// unit that has begun. They wait for the end of the longest one and for the
/// sync word behind it: more than there are of the shortest, whose header alone
/// has eight bytes.
const ALIKE: usize = UNIT / 8;
/// How many bytes without a sync word come before the splitter is asked again
/// what they are.
const LOOK: usize = READ_BYTES / 8;

const SECOND: u32 = 1_000_000_000;
/// So many steps in a row, each shorter than a unit and all on one straight
/// line, are a clock that is off.
const EVEN: usize = 8;
/// The longest drift, in nanoseconds, that no line of a run says.
const SAID_DRIFT: u64 = 10_000_000;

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

impl Step {
    /// Where the timestamps lie beside the sound behind it.
    const fn line(&self) -> i64 {
        self.timestamp_ns.saturating_sub(self.sound_ns)
    }
}

/// Why nothing is measured by the timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unmeasured {
    /// No block with a timestamp was read.
    NoTimestamp,
    /// The file has an edit list that does more than move the sound once.
    EditList,
    /// It has one that moves the sound by more than three centuries.
    FarEdit,
    /// No block with a timestamp begins where a unit of the sound does, or
    /// one alone of several.
    NoUnit,
    /// More blocks than can wait began before there was a unit to be found.
    Waiting,
}

impl std::fmt::Display for Unmeasured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoTimestamp => "no block with a timestamp was read",
            Self::EditList => "the edit list of the track does more than move the sound once",
            Self::FarEdit => {
                "the edit list of the track moves the sound by more than three centuries"
            }
            Self::NoUnit => {
                "fewer than two blocks with a timestamp begin where a unit of the sound does"
            }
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
    rate: u32,
    /// The samples of the last unit.
    unit: u64,
}

impl Sound {
    /// A unit of `samples` at `rate` per second, which is not 0.
    fn add(&mut self, samples: u64, rate: u32) {
        if rate != self.rate {
            self.before = self.ns();
            (self.samples, self.rate) = (0, rate);
        }
        self.unit = samples;
        self.samples = self.samples.saturating_add(samples);
        let rate = u64::from(rate);
        if self.samples >= rate {
            let whole = (self.samples / rate).saturating_mul(SECOND.into());
            self.before = self.before.saturating_add_unsigned(whole);
            self.samples %= rate;
        }
    }

    /// Rounded here, and never summed up from what was rounded.
    fn ns(&self) -> i64 {
        // both are below 2^32: the samples are fewer than the rate
        let part = self.samples * u64::from(SECOND);
        let part = part.checked_div(self.rate.into()).unwrap_or(0);
        self.before.saturating_add_unsigned(part)
    }

    /// The time of the last unit.
    fn unit_ns(&self) -> u64 {
        let long = self.unit.saturating_mul(SECOND.into());
        long.checked_div(self.rate.into()).unwrap_or(0)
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

    /// Of an AC-3 or E-AC-3 track, whose syncframes are followed.
    pub fn of_ac3() -> Self {
        Self::new(Units::Ac3(Ac3 {
            splitter: Splitter::new(READ_BYTES),
            before: 0,
            last: 0,
            half: false,
            unread: None,
        }))
    }

    /// The same, of a track whose sound is not where its timestamps say.
    pub fn unmeasured(mut self, why: Unmeasured) -> Self {
        self.line.found.why_not = Some(why);
        self
    }

    fn new(units: Units) -> Self {
        let line = Line {
            sound: Sound::default(),
            next: None,
            marks: VecDeque::new(),
            start: None,
            from: None,
            first: None,
            at: None,
            sound_at: 0,
            left: None,
            run: Run::default(),
            found: Timestamps::of("units"),
        };
        Self { units, line }
    }

    /// The step the timestamps of the track are written in.
    pub fn count_in(&mut self, tick_ns: u64) {
        self.line.found.tick_ns = tick_ns;
    }

    /// A block begins behind the bytes read so far.
    pub fn mark(&mut self, mark: Mark) {
        self.line.next = Some(mark);
    }

    /// The next bytes of the track.
    pub fn read(&mut self, bytes: &[u8]) {
        match &mut self.units {
            _ if bytes.is_empty() => {}
            Units::TrueHd(units) => units.read(bytes, &mut self.line),
            Units::Ac3(units) => units.read(bytes, &mut self.line),
        }
    }

    /// The track ends here.
    pub fn finish(&mut self) {
        match &mut self.units {
            Units::TrueHd(units) => {
                let held = std::mem::take(&mut units.held);
                units.find(&held, &mut self.line, true);
            }
            Units::Ac3(units) => {
                units.splitter.finish();
                units.find(&mut self.line);
            }
        }
        self.line.pass(u64::MAX);
    }

    /// What was found, up to here.
    pub fn found(&self) -> Timestamps {
        let line = &self.line;
        let mut found = line.found.clone();
        let by_edits = matches!(
            found.why_not,
            Some(Unmeasured::EditList | Unmeasured::FarEdit)
        );
        if found.first_ns.is_none() && !by_edits {
            found.why_not = Some(Unmeasured::NoTimestamp);
        } else if found.blocks == 0 || found.blocks == 1 && found.unmatched_blocks > 0 {
            found.why_not.get_or_insert(Unmeasured::NoUnit);
        }
        if found.why_not.is_some() {
            // what was found up to there is no measurement of the track
            return Timestamps {
                first_ns: found.first_ns,
                last_ns: found.last_ns,
                tick_ns: found.tick_ns,
                why_not: found.why_not,
                blocks: found.blocks,
                derived_frames: found.derived_frames,
                unmatched_blocks: found.unmatched_blocks,
                ..Timestamps::of(found.basis)
            };
        }
        found.sound_ns = Some(line.sound.ns());
        let (mut last, mut run) = (line.at, line.run.clone());
        // nothing is behind it that says it is a stray one
        if let Some(step) = line.left {
            run.step(step, line.sound_at, line.sound.unit_ns(), &mut found);
            last = Some(step.line());
        }
        run.end(&mut found);
        // one timestamp is where it is, and runs nowhere
        if let (2.., Some(first), Some(last)) = (found.blocks, line.first, last) {
            let ran = last.saturating_sub(first);
            let ran = ran.saturating_sub(found.gaps_ns);
            found.drift_ns = Some(ran.saturating_add(found.overlaps_ns));
        }
        found
    }
}

/// Where the timestamps lie beside the sound.
#[derive(Debug)]
struct Line {
    sound: Sound,
    /// The block that begins next. It counts once there is a byte of it: one
    /// without any has no sound, and gives way to the one behind it.
    next: Option<Mark>,
    /// The blocks that may begin with a unit.
    marks: VecDeque<Mark>,
    /// The first block with a timestamp, until the units are followed past the
    /// place in the track where it begins: that place, and the timestamp.
    start: Option<(u64, i64)>,
    /// Between which two the first of the next is, where the first timestamp
    /// is of a block before the first stamp.
    from: Option<(i64, i64)>,
    /// Timestamp less sound: at the first stamp, and at the last one that
    /// goes on from the one before it.
    first: Option<i64>,
    at: Option<i64>,
    /// The sound before the last of these.
    sound_at: i64,
    /// A stamp that left the line; what follows it says whether the sound did
    /// or the stamp alone.
    left: Option<Step>,
    run: Run,
    /// What is counted up to here, and why that is no measurement.
    found: Timestamps,
}

impl Line {
    /// The next block, if there is one: there is a byte of it.
    fn enter(&mut self) -> Option<Mark> {
        let mark = self.next.take()?;
        if self.found.first_ns.is_none() {
            self.found.first_ns = mark.timestamp_ns;
            self.start = mark.timestamp_ns.map(|ns| (mark.track_offset, ns));
        }
        self.found.last_ns = mark.timestamp_ns.or(self.found.last_ns);
        Some(mark)
    }

    /// The block `mark` waits for a unit, with up to `most` of them. Where one
    /// has `begun` and is still to end, the block begins in it.
    fn wait(&mut self, mark: Mark, most: usize, begun: bool) {
        if self.marks.len() >= most {
            self.found.unmatched_blocks += 1;
            if begun {
                return;
            }
            self.found.why_not.get_or_insert(Unmeasured::Waiting);
            self.marks.pop_front();
        }
        self.marks.push_back(mark);
    }

    /// The last block that waits does not begin like a unit.
    fn refuse(&mut self) {
        if self.marks.pop_back().is_some() {
            self.found.unmatched_blocks += 1;
        }
    }

    /// The marks before the byte `at` of the track, where no unit begins.
    fn pass(&mut self, at: u64) {
        let before = |of: &mut Mark| of.track_offset < at;
        while self.marks.pop_front_if(before).is_some() {
            self.found.unmatched_blocks += 1;
        }
    }

    /// The units are followed up to the byte `done` of the track. The last one
    /// ends there with the sound `before` it, or what lies there is none.
    fn reach(&mut self, done: u64, before: Option<i64>) {
        if let Some((_, ns)) = self.start.take_if(|(at, _)| *at < done) {
            // what is missing from there to the first stamp is a gap. In
            // a unit it may be the time of that or of what is behind it
            let to = |sound: i64| ns.saturating_sub(sound);
            let sound = self.sound.ns();
            self.from = Some((to(sound), to(before.unwrap_or(sound))));
            self.sound_at = before.unwrap_or(sound);
        }
        self.pass(done);
    }

    /// A unit begins at the byte `at` of the track.
    fn begin(&mut self, at: u64) {
        self.pass(at);
        let Some(mark) = self.marks.pop_front_if(|of| of.track_offset == at) else {
            return;
        };
        self.found.derived_frames += mark.frames.saturating_sub(1);
        if let Some(timestamp_ns) = mark.timestamp_ns {
            self.found.blocks += 1;
            self.stamp(mark, timestamp_ns);
        }
    }

    fn stamp(&mut self, mark: Mark, timestamp_ns: i64) {
        let sound_ns = self.sound.ns();
        let here = timestamp_ns.saturating_sub(sound_ns);
        let from = self.from.map_or(here, |(low, high)| here.clamp(low, high));
        let mut line = *self.at.get_or_insert(from);
        self.first.get_or_insert(from);
        let tick_ns = self.found.tick_ns;
        let on = |line: i64| here.abs_diff(line) <= tick_ns;
        if let Some(step) = self.left.take() {
            // one that leaves it again the same way bears the step out as well:
            // there can be one at each of two blocks. One that turns back does
            // not, and is held against the line the sound was on
            let further = (here > step.line()) == (step.length_ns > 0);
            if on(line) || !on(step.line()) && !further {
                self.found.stray_timestamps += 1;
            } else {
                let unit_ns = self.sound.unit_ns();
                self.run.step(step, self.sound_at, unit_ns, &mut self.found);
                line = step.line();
                self.sound_at = step.sound_ns;
            }
        }
        if on(line) {
            line = here;
            self.sound_at = sound_ns;
        } else {
            self.left = Some(Step {
                track_offset: mark.track_offset,
                offset: mark.offset,
                timestamp_ns,
                sound_ns,
                length_ns: here.saturating_sub(line),
            });
        }
        self.at = Some(line);
    }
}

/// Steps that may be a clock that is off by more than a step of the timestamps
/// from one block to the next. No unit is missing at a step that is shorter than
/// one; where many of those lie on a straight line, the timestamps run away from
/// the sound evenly, and that is drift.
#[derive(Debug, Clone, Default)]
struct Run {
    /// The sound before the stamp it begins behind, and where that one lies
    /// beside it.
    from: (i64, i64),
    /// How steep a line through there can be that no stamp at a step is further
    /// from than rounding.
    least: f64,
    most: f64,
    count: usize,
    /// The steps, as long as they are too few.
    held: Vec<Step>,
}

impl Run {
    /// The next step, which has the stamp behind `sound_ns` of sound before it.
    fn step(&mut self, step: Step, sound_ns: i64, unit_ns: u64, found: &mut Timestamps) {
        let to = (step.sound_ns, step.line());
        // with no sound before it since the last stamp it is no drift either
        if step.length_ns.unsigned_abs() >= unit_ns || step.sound_ns <= sound_ns {
            if self.count < EVEN {
                self.end(found);
            }
            // the drift goes on from behind it
            self.from = to;
            found.step(step);
            return;
        }
        let from = (sound_ns, step.line().saturating_sub(step.length_ns));
        if self.count == 0 || !self.passes(from, found.tick_ns) || !self.passes(to, found.tick_ns) {
            self.end(found);
            self.from = from;
            (self.least, self.most) = (f64::NEG_INFINITY, f64::INFINITY);
            self.passes(to, found.tick_ns);
        }
        self.count += 1;
        if self.count < EVEN {
            self.held.push(step);
        } else {
            self.held.clear();
        }
    }

    /// Whether a line goes past the stamp at `to` as well.
    fn passes(&mut self, to: (i64, i64), tick_ns: u64) -> bool {
        let sound = to.0.saturating_sub(self.from.0) as f64;
        let off = to.1.saturating_sub(self.from.1) as f64;
        if sound > 0.0 {
            // the sound is rounded too
            let tick = tick_ns as f64 + 1.0;
            self.least = self.least.max((off - tick) / sound);
            self.most = self.most.min((off + tick) / sound);
        }
        self.least <= self.most
    }

    /// It goes on no further: too few steps are each what it is.
    fn end(&mut self, found: &mut Timestamps) {
        self.held.drain(..).for_each(|step| found.step(step));
        self.count = 0;
    }
}

/// How the units of a track are found.
#[derive(Debug)]
// there is one of them for a track
#[allow(clippy::large_enum_variant)]
enum Units {
    TrueHd(TrueHd),
    Ac3(Ac3),
}

/// The syncframes of an AC-3 or E-AC-3 stream, by the splitter the decoder
/// has. A unit is one with samples of its own that follow in time: an
/// independent frame of programme 0, which is what the decoder takes where it
/// is not told of another. What depends on it, and other programmes, sound at
/// the same time.
#[derive(Debug)]
struct Ac3 {
    splitter: Splitter,
    /// The sound before the unit the splitter is in, or, behind bytes that are
    /// none, all there is.
    before: i64,
    /// The last byte, and whether it is all there is of the last block that
    /// waits: the first half of a sync word.
    last: u8,
    half: bool,
    /// How many bytes came since the splitter was asked, where it holds no
    /// sync word: to look through all of them again for each few more would
    /// have no end.
    unread: Option<usize>,
}

impl Ac3 {
    fn read(&mut self, bytes: &[u8], line: &mut Line) {
        // a sync word can lie in two reads
        let goes_on = self.last == 0x0b && bytes[0] == 0x77;
        self.last = bytes[bytes.len() - 1];
        if std::mem::take(&mut self.half) && !goes_on {
            line.refuse();
        }
        // a frame begins with a sync word, so a block that does not is none's.
        // The others wait, also in a frame that has begun: with a header that
        // is wrong it is none, and they are the frames
        if let Some(mark) = line.enter() {
            self.half = bytes == [0x0b];
            if self.half || bytes.starts_with(&[0x0b, 0x77]) {
                line.wait(mark, ALIKE, false);
            } else {
                line.found.unmatched_blocks += 1;
            }
        }
        self.splitter.push(bytes);
        if let Some(unread) = &mut self.unread
            && !goes_on
            && find_sync(bytes, 0).is_none()
        {
            *unread += bytes.len();
            if *unread < LOOK {
                return;
            }
        }
        self.find(line);
        self.unread = self.splitter.is_lost().then_some(0);
    }

    fn find(&mut self, line: &mut Line) {
        loop {
            let done = match self.splitter.next() {
                Split::Frame {
                    offset,
                    bytes,
                    header,
                    ..
                } => {
                    if header.stream_type != StreamType::Dependent && header.substream_id == 0 {
                        self.before = line.sound.ns();
                        line.begin(offset);
                        line.sound.add(header.samples() as u64, header.sample_rate);
                    }
                    offset + bytes.len() as u64
                }
                Split::Gap { offset, bytes, .. } => {
                    self.before = line.sound.ns();
                    offset + bytes
                }
                // of a splitter that conceals, which this one does not
                Split::Lost(_) => continue,
                Split::Wait | Split::End => break,
            };
            line.reach(done, Some(self.before));
        }
    }
}

/// The access units of a TrueHD or MLP stream, as the decoder is given them.
/// They are looked for where the bytes are, and what is kept of those is what
/// a read ends in the middle of.
#[derive(Debug, Default)]
struct TrueHd {
    framer: Framer,
    /// Not asked for: the stream is judged where it is decoded.
    stats: ExtractStats,
    held: Vec<u8>,
    /// The byte of the track that `held` begins with, or, where that is
    /// empty, the next one.
    at: u64,
    /// The samples of a unit and their rate, where the stream says them.
    time: Option<(u16, u32)>,
}

impl TrueHd {
    fn read(&mut self, mut bytes: &[u8], line: &mut Line) {
        if let Some(mark) = line.enter() {
            let begun = self.framer.is_locked() && !self.held.is_empty();
            // a unit that has begun can turn out to be none, and the blocks in
            // it to be units: they go on waiting until that is found
            let many = begun || line.marks.len() > WAITING;
            line.wait(mark, if many { ALIKE } else { WAITING }, begun);
        }
        while !self.held.is_empty() {
            let (before, n) = (self.held.len(), bytes.len().min(UNIT));
            let mut held = std::mem::take(&mut self.held);
            held.extend_from_slice(&bytes[..n]);
            let done = self.find(&held, line, false);
            if done < before {
                held.drain(..done);
                self.held = held;
                bytes = &bytes[n..];
                if bytes.is_empty() {
                    return;
                }
            } else {
                // the rest is where it came from
                bytes = &bytes[done - before..];
            }
        }
        let done = self.find(bytes, line, false);
        self.held.extend_from_slice(&bytes[done..]);
    }

    /// Finds the units in `bytes`, the next ones; how many of them it is done
    /// with.
    fn find(&mut self, bytes: &[u8], line: &mut Line, at_end: bool) -> usize {
        let mut at = Window {
            buf: bytes,
            base: self.at,
            pos: 0,
            stats: &mut self.stats,
        };
        while at.pos < bytes.len()
            && let Ok(Some(unit)) = self.framer.next_frame(&mut at, at_end)
        {
            let (start, end) = (unit.range.start, unit.range.end);
            let first = line.start.is_some();
            if first {
                line.reach(self.at + start as u64, None);
            }
            let before = first.then(|| line.sound.ns());
            if unit.has_major_sync {
                let sync = self.framer.major_sync();
                self.time = sync.and_then(|of| of.samples_per_au().zip(of.sampling_frequency()));
            }
            line.begin(self.at + start as u64);
            if let Some((samples, rate)) = self.time {
                line.sound.add(samples.into(), rate);
            }
            if first {
                line.reach(self.at + end as u64, before);
            }
        }
        let done = at.pos;
        self.at += done as u64;
        line.pass(self.at);
        done
    }
}

/// What the timestamps of a file say of the sound of its track.
///
/// They change nothing about what is decoded, and what is found here is no
/// fault of the stream. The file is told where the sound lies beside the
/// picture by them alone: the picture itself is not looked at.
#[derive(Debug, Clone)]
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
    /// How much sound was read; `None` where there is a reason in `why_not`.
    pub sound_ns: Option<i64>,
    /// What that is counted by: the `units` of the stream.
    pub basis: &'static str,
    /// Why the timestamps could not be held against the sound. There are then
    /// no gaps, overlaps, stray timestamps or drift here, and only what is
    /// counted of the blocks is so.
    pub why_not: Option<Unmeasured>,
    /// The blocks with a timestamp that begin with a unit of the sound.
    pub blocks: u64,
    /// The frames laced behind the first of their block, whose time only
    /// follows from it.
    pub derived_frames: u64,
    /// The blocks that begin where no unit of the sound does.
    pub unmatched_blocks: u64,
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
    /// Single timestamps out of line that the next one does not bear out: it is
    /// in line again, or turns back and is on neither line.
    pub stray_timestamps: u64,
    /// By how much the timestamps ran away from the sound beside the gaps and
    /// overlaps; above 0 they are the slower ones. `None` where fewer than two
    /// were held against it.
    pub drift_ns: Option<i64>,
}

impl Timestamps {
    /// Before anything is read.
    const fn of(basis: &'static str) -> Self {
        Self {
            first_ns: None,
            last_ns: None,
            tick_ns: 0,
            sound_ns: None,
            basis,
            why_not: None,
            blocks: 0,
            derived_frames: 0,
            unmatched_blocks: 0,
            gaps: 0,
            gaps_ns: 0,
            overlaps: 0,
            overlaps_ns: 0,
            steps: Vec::new(),
            stray_timestamps: 0,
            drift_ns: None,
        }
    }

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
            said.push(format!(
                "timestamps: not held against the sound, since {why}"
            ));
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
        // less is in the report alone
        let far = self.drift_ns.filter(|ns| ns.unsigned_abs() > SAID_DRIFT);
        if let (true, Some(drift), Some(sound)) = (self.drifts(), far, self.sound_ns) {
            said.push(format!(
                "timestamps: they run {} {} than the sound over {} of it",
                seconds(drift.saturating_abs()),
                if drift > 0 { "longer" } else { "shorter" },
                seconds(sound)
            ));
        }
        said
    }

    /// The `timestamps` of a report.
    pub(super) fn to_json(&self) -> Value {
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
            "sound_ns": self.sound_ns,
            "basis": self.basis,
            "why_not": self.why_not.map(|why| why.to_string()),
            "blocks": self.blocks,
            "derived_frames": self.derived_frames,
            "unmatched_blocks": self.unmatched_blocks,
            "gaps": self.gaps,
            "gaps_ns": self.gaps_ns,
            "overlaps": self.overlaps,
            "overlaps_ns": self.overlaps_ns,
            "steps": steps,
            "stray_timestamps": self.stray_timestamps,
            "drift_ns": self.drift_ns,
            "drifts": self.drifts(),
        })
    }
}

/// `ns` in seconds: to the millisecond timestamps commonly have, and what is
/// less than one in full, since it is not nothing.
fn seconds(ns: i64) -> String {
    let long = ns as f64 / SECOND as f64;
    if (1..1_000_000).contains(&ns.unsigned_abs()) {
        format!("{long} s")
    } else {
        format!("{long:.3} s")
    }
}

#[cfg(test)]
mod tests;
