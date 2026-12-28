//! The samples of a TrueHD presentation that rest on access units which are
//! missing, and the bursts among them.
//!
//! A TrueHD access unit goes on from the filter states and the parameters of
//! the ones before it, back to a restart header. Where units are missing,
//! the ones after them decode all the same, to samples that may be right,
//! nearly right or noise at full scale, until every substream of the
//! presentation has had a restart header. The input timing says where that is
//! ([`oadec_truehd::Decoded::lost_before`]); nothing says which samples are
//! wrong. So the samples are kept, as most of them are of use, and what is
//! louder than the programme was before the loss is taken for a burst, which
//! is muted ([`OnBurst::Mute`]).
//!
//! A stream without such a place comes out as it was decoded, bit for bit.

use std::collections::VecDeque;
use std::io::{self, Write};

use serde_json::{Value, json};

use crate::integrity::MISSING_LISTED;

/// What a decode does with a burst after access units that are missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnBurst {
    /// Mute the presentation from the access unit it begins in to the next
    /// restart header.
    #[default]
    Mute,
    /// Write what was decoded.
    Keep,
}

/// How far the output may rise over its peak before the loss: 6 dB.
const RISE: f64 = 1.995_262_314_968_88;
/// The least peak before the loss that is reckoned with, -60 dBFS, in steps
/// of 24 bits.
const FLOOR: f64 = 8_388.608;
/// A peak that is a burst after any programme, -1 dBFS.
const LOUD: f64 = 7_476_354.75;
/// Full scale of 24 bits.
const FULL: f64 = 8_388_608.0;

/// A stretch of the output that rests on access units which are missing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Suspect {
    /// The first byte of the access unit after the missing ones.
    pub byte_offset: u64,
    /// Its first sample in the output; `None` where there is no output.
    pub sample: Option<u64>,
    /// The samples per channel from there to the restart header that ends
    /// the stretch, to the next place units are missing, or to the end.
    pub samples: u64,
    /// The peak of what was decoded there, in steps of 24 bits; `None` where
    /// nothing was.
    pub peak: Option<u32>,
    pub muted: Option<Muted>,
    /// The lossless check of the restart header that ends the stretch holds
    /// over it: nothing is missing, and the sound is the encoder's.
    pub sound: bool,
}

/// What is muted of a stretch: from the first burst in it to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Muted {
    /// The first sample muted in any channel, in the output.
    pub sample: u64,
    /// The samples per channel from there on.
    pub samples: u64,
    /// The channels muted.
    pub channels: u32,
}

impl Suspect {
    /// The peak in dBFS; `None` for silence.
    #[must_use]
    pub fn peak_dbfs(&self) -> Option<f64> {
        let peak = self.peak.filter(|&peak| peak > 0)?;
        Some(20.0 * (f64::from(peak) / FULL).log10())
    }

    /// The entry of a report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = json!({
            "byte_offset": self.byte_offset,
            "sample": self.sample,
            "samples": self.samples,
        });
        if self.sound {
            entry["sound"] = json!(true);
        }
        if self.peak.is_some() {
            entry["peak_dbfs"] = json!(self.peak_dbfs().map(|db| (db * 10.0).round() / 10.0));
            entry["muted"] = json!(self.muted.map(|muted| json!({
                "sample": muted.sample,
                "samples": muted.samples,
                "channels": muted.channels,
            })));
        }
        entry
    }
}

impl std::fmt::Display for Suspect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let are = if self.sound { "seem to be" } else { "are" };
        write!(
            f,
            "access units {are} missing right before byte {}",
            self.byte_offset
        )?;
        if let Some(sample) = self.sample {
            write!(f, " (output sample {sample})")?;
        }
        write!(
            f,
            "; the {} samples from there to the next restart header ",
            self.samples
        )?;
        f.write_str(if self.sound {
            "are sound: the lossless check of that header holds over them"
        } else {
            "rest on them and may be wrong"
        })?;
        if let Some(muted) = self.muted {
            let s = if muted.channels == 1 { "" } else { "s" };
            write!(
                f,
                "; {} channel{s} muted from sample {} on",
                muted.channels, muted.sample
            )?;
        }
        if let Some(db) = self.peak_dbfs() {
            write!(f, ", decoded peak {db:+.1} dBFS")?;
        }
        Ok(())
    }
}

/// The places of a stream at which access units are missing: every one
/// counted, the first `MISSING_LISTED` kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SuspectList {
    kept: Vec<Suspect>,
    count: u64,
    sound: u64,
    muted: u64,
}

/// Places the text of a report has a line each for.
const SAID: usize = 20;

impl SuspectList {
    /// Counts a place, and keeps it if there is room.
    pub fn push(&mut self, place: Suspect) {
        self.count += 1;
        self.sound += u64::from(place.sound);
        self.muted += place.muted.map_or(0, |muted| muted.samples);
        if self.kept.len() < MISSING_LISTED {
            self.kept.push(place);
        }
    }

    /// The first places, in the order of the stream.
    #[must_use]
    pub fn kept(&self) -> &[Suspect] {
        &self.kept
    }

    /// How many places there are, kept or not.
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    /// Whether every place there is turned out to be sound.
    #[must_use]
    pub const fn is_sound(&self) -> bool {
        self.sound == self.count
    }

    /// The samples muted, per channel.
    #[must_use]
    pub const fn muted(&self) -> u64 {
        self.muted
    }

    /// The list as a report has it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let places: Value = self.kept.iter().map(Suspect::to_json).collect();
        json!({"count": self.count, "muted_samples": self.muted, "places": places})
    }

    /// Writes a line for each of the first places, and one for the others.
    ///
    /// # Errors
    /// What writing gives.
    pub fn print(&self, out: &mut dyn Write) -> io::Result<()> {
        for place in self.kept.iter().take(SAID) {
            writeln!(out, "suspect: {place}")?;
        }
        let more = self.count - self.kept.len().min(SAID) as u64;
        if more > 0 {
            let s = if more == 1 { "" } else { "s" };
            writeln!(out, "suspect: {more} more place{s}")?;
        }
        Ok(())
    }
}

/// The places found by the headers alone, for what decodes no samples: the
/// checks of `verify`, and a decode of the metadata.
#[derive(Debug, Clone, Default)]
pub(crate) struct Places {
    list: SuspectList,
    open: Option<Suspect>,
    /// The substreams without a restart header since, a bit each.
    waiting: u8,
}

impl Places {
    /// Takes an access unit of `samples` samples whose restart headers are of
    /// the substreams `restarts`; the presentation has those of `all`. `late` is
    /// [`oadec_truehd::TimingModel::late_arrival`] of it.
    pub(crate) fn take(
        &mut self,
        late: bool,
        restarts: u8,
        all: u8,
        (byte_offset, sample): (u64, Option<u64>),
        samples: u64,
    ) {
        let lost = late && restarts == 0;
        self.waiting = if lost { all } else { self.waiting & !restarts };
        if (lost || self.waiting == 0)
            && let Some(place) = self.open.take()
        {
            self.list.push(place);
        }
        if lost {
            self.open = Some(Suspect {
                byte_offset,
                sample,
                samples: 0,
                peak: None,
                muted: None,
                sound: false,
            });
        }
        self.pass(samples);
    }

    /// The configuration is another from here on: a stretch ends with the
    /// one it is in.
    pub(crate) fn close(&mut self) {
        if let Some(place) = self.open.take() {
            self.list.push(place);
        }
    }

    /// `samples` samples more, of a unit that says nothing.
    pub(crate) fn pass(&mut self, samples: u64) {
        if let Some(place) = &mut self.open {
            place.samples += samples;
        }
    }

    /// The places of the stream, whose end this is.
    pub(crate) fn end(&self) -> SuspectList {
        let mut list = self.list.clone();
        if let Some(place) = self.open {
            list.push(place);
        }
        list
    }
}

/// The substreams of `au` that have a restart header, a bit each.
pub(crate) fn restarts_of(au: &oadec_truehd::AccessUnit) -> u8 {
    let entries = au.directory.iter().enumerate();
    entries.fold(0, |mask, (i, e)| {
        mask | u8::from(!e.restart_nonexistent) << i
    })
}

/// What the decoder says of the samples of an access unit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heard {
    /// [`oadec_truehd::Decoded::lost_before`].
    pub lost_before: bool,
    /// [`oadec_truehd::Decoded::suspect`].
    pub suspect: bool,
    /// They are the silence that stands in for damage.
    pub concealed: bool,
    /// The lossless check of the restart header that ends the stretch holds
    /// ([`crate::vouch`]).
    pub sound: bool,
    pub byte_offset: u64,
    /// The first of them in the output.
    pub sample: u64,
    pub rate: u32,
}

/// What of a presentation a burst mutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Reach {
    /// All of it: its channels are one sound field.
    #[default]
    Presentation,
    /// The channel the burst is in, held to its own peak: an object, or a
    /// channel of the bed beside it.
    Channel,
}

impl Reach {
    /// That of a presentation of `channels` channels, the first `labels` of
    /// which have one: the others are objects.
    pub(crate) const fn of(channels: usize, labels: usize) -> Self {
        if channels > labels {
            Self::Channel
        } else {
            Self::Presentation
        }
    }
}

/// Finds the stretches that rest on missing access units, and mutes the
/// bursts in them.
#[derive(Debug, Default)]
pub(crate) struct Guard {
    pub(crate) on: OnBurst,
    pub(crate) reach: Reach,
    /// The peak of each of the last units that are sound, and their samples:
    /// the last 500 ms. One over all channels or one of each, as `reach` has
    /// a burst held to; the other list is empty.
    all: VecDeque<(f32, u32)>,
    each: VecDeque<(Peaks, u32)>,
    held: u32,
    /// The stretch the output is in, and the peaks that are a burst there.
    open: Option<(Suspect, [f64; 16])>,
    /// The channels that are muted, and those coming back, a bit each.
    muted: u16,
    rising: u16,
    /// The samples each of them has of its fade behind it, which a short
    /// unit can end inside of, and what a channel fades down from.
    faded: [usize; 16],
    from: [i32; 16],
    /// The last row written.
    last: [i32; 16],
    buf: Vec<[i32; 16]>,
}

/// The largest magnitude of each channel, and of what else is in the columns
/// past them that are walked with them. A sample of 24 bits is exact in it,
/// and a burst over that right to seven digits.
type Peaks = [f32; 16];

fn peaks(rows: &[[i32; 16]], channels: usize) -> Peaks {
    // Every unit of a decode on threads comes here: no more columns than
    // there are channels in, and as `f32`, which every x86-64 compares several
    // of at a time.
    fn of<const N: usize>(rows: &[[i32; 16]]) -> Peaks {
        let (mut most, mut least) = ([0f32; N], [0f32; N]);
        for row in rows {
            for c in 0..N {
                let v = row[c] as f32;
                most[c] = if v > most[c] { v } else { most[c] };
                least[c] = if v < least[c] { v } else { least[c] };
            }
        }
        let mut peaks = [0f32; 16];
        for c in 0..N {
            peaks[c] = if most[c] > -least[c] {
                most[c]
            } else {
                -least[c]
            };
        }
        peaks
    }
    match channels {
        0..=2 => of::<2>(rows),
        3..=6 => of::<6>(rows),
        7..=8 => of::<8>(rows),
        9..=12 => of::<12>(rows),
        _ => of::<16>(rows),
    }
}

/// The largest of `peaks`.
fn most(peaks: &[f32]) -> f32 {
    peaks.iter().fold(0., |a, &b| if b > a { b } else { a })
}

/// Adds the `peak` of a unit of `samples` samples to `before`, which has
/// `held` of them, and lets go of the first ones that 500 ms go without.
fn keep<T>(before: &mut VecDeque<(T, u32)>, held: &mut u32, peak: T, samples: u32, rate: u32) {
    before.push_back((peak, samples));
    *held += samples;
    while let Some(&(_, first)) = before.front()
        && *held - first >= rate / 2
    {
        *held -= first;
        before.pop_front();
    }
}

/// The samples of a fade: 32 at 48 kHz.
const fn fade(rate: u32) -> usize {
    match rate {
        0..=48_000 => 32,
        48_001..=96_000 => 64,
        _ => 128,
    }
}

/// `v` in a raised cosine that comes to 1 at `n - 1`.
fn raised(v: i32, i: usize, n: usize) -> i32 {
    let gain = 0.5 - 0.5 * (std::f64::consts::PI * (i + 1) as f64 / n as f64).cos();
    (f64::from(v) * gain).round() as i32
}

impl Guard {
    pub(crate) fn new(on: OnBurst) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    /// The channels are others from here on: no peak before says anything,
    /// and the stretch noted in `list` ends with those it is in.
    pub(crate) fn change(&mut self, list: &mut SuspectList) {
        list_open(&mut self.open, list);
        *self = Self {
            buf: std::mem::take(&mut self.buf),
            ..Self::new(self.on)
        };
    }

    /// Silence comes before the next samples.
    pub(crate) fn silence(&mut self) {
        self.last = [0; 16];
    }

    /// Takes the samples of a unit and gives those to write, noting in
    /// `list` the stretch that ends with it. `told` are their peaks, where
    /// the decoder has them.
    pub(crate) fn take<'a>(
        &'a mut self,
        pcm: &'a [[i32; 16]],
        channels: usize,
        told: Option<&Peaks>,
        unit: Heard,
        list: &mut SuspectList,
    ) -> &'a [[i32; 16]] {
        if unit.lost_before || (!unit.suspect && self.open.is_some()) {
            self.turn(unit, list);
        }
        // a unit can end before its first sample
        let Some(&last) = pcm.last() else { return pcm };
        // The columns past the channels say nothing: they hold what was read
        // into the same memory before, which had more channels.
        let peaks = || {
            let mut peaks = told.map_or_else(|| peaks(pcm, channels), |told| *told);
            peaks[channels.min(16)..].fill(0.);
            peaks
        };
        if self.open.is_some() {
            self.hear(pcm, channels, &peaks(), unit);
        }
        let sound = self.open.as_ref().is_none_or(|(place, _)| place.sound);
        if sound && self.on == OnBurst::Mute && !unit.concealed {
            let (peaks, samples) = (peaks(), pcm.len() as u32);
            let held = &mut self.held;
            match self.reach {
                Reach::Presentation => {
                    keep(&mut self.all, held, most(&peaks), samples, unit.rate);
                }
                Reach::Channel => keep(&mut self.each, held, peaks, samples, unit.rate),
            }
        }
        if self.muted | self.rising != 0 {
            return self.fade(pcm, fade(unit.rate));
        }
        self.last = last;
        pcm
    }

    /// `unit` ends the stretch the output is in, begins one, or both.
    #[cold]
    fn turn(&mut self, unit: Heard, list: &mut SuspectList) {
        list_open(&mut self.open, list);
        if unit.lost_before {
            let place = Suspect {
                byte_offset: unit.byte_offset,
                sample: Some(unit.sample),
                samples: 0,
                peak: None,
                muted: None,
                sound: unit.sound,
            };
            // of what came before the first of several losses in a row
            self.open = Some((place, self.limits()));
        }
        if !unit.lost_before || unit.sound {
            // a fade that is under way turns round where it is
            let n = fade(unit.rate);
            for c in (0..16).filter(|c| self.muted & (1 << c) != 0) {
                self.faded[c] = n - self.faded[c].min(n);
            }
            self.rising |= std::mem::take(&mut self.muted);
        }
    }

    /// The samples of a unit in a stretch: which channels go silent in it.
    #[cold]
    fn hear(&mut self, pcm: &[[i32; 16]], channels: usize, peaks: &Peaks, unit: Heard) {
        let Some((place, limits)) = &mut self.open else {
            return;
        };
        place.samples += pcm.len() as u64;
        place.peak = place.peak.max(Some(most(peaks) as u32));
        if self.on == OnBurst::Keep || place.sound {
            return;
        }
        for (c, (&peak, limit)) in peaks.iter().zip(limits).enumerate() {
            if f64::from(peak) > *limit || f64::from(peak) >= LOUD {
                let falls = !self.muted
                    & match self.reach {
                        Reach::Presentation => u16::MAX,
                        Reach::Channel => 1 << c,
                    };
                for c in (0..16).filter(|c| falls & (1 << c) != 0) {
                    (self.faded[c], self.from[c]) = (0, self.last[c]);
                }
                self.muted |= falls;
                self.rising &= !falls;
            }
        }
        if self.muted != 0 {
            let told = place.muted.get_or_insert(Muted {
                sample: unit.sample,
                samples: 0,
                channels: 0,
            });
            told.samples += pcm.len() as u64;
            told.channels = (self.muted.count_ones()).min(channels as u32);
        }
    }

    /// `pcm` with the channels muted silent and those coming back rising,
    /// over `n` samples each.
    #[cold]
    fn fade(&mut self, pcm: &[[i32; 16]], n: usize) -> &[[i32; 16]] {
        self.buf.clear();
        self.buf.extend_from_slice(pcm);
        let fading = self.muted | self.rising;
        for c in (0..16).filter(|c| fading & (1 << c) != 0) {
            let falls = self.muted & (1 << c) != 0;
            for row in &mut self.buf {
                let i = self.faded[c];
                if falls {
                    row[c] = if i < n {
                        self.from[c] - raised(self.from[c], i, n)
                    } else {
                        0
                    };
                } else if i < n {
                    row[c] = raised(row[c], i, n);
                }
                self.faded[c] = n.min(self.faded[c] + 1);
            }
            if !falls && self.faded[c] >= n {
                self.rising &= !(1 << c);
            }
        }
        self.last = self.buf.last().copied().unwrap_or_default();
        &self.buf
    }

    /// The stretch the output ends in, for a summary.
    pub(crate) fn still_open(&self) -> Option<Suspect> {
        self.open.map(|(place, _)| place)
    }

    /// The peak that is a burst in each channel, after what was written. With
    /// less than 500 ms of it that is what there is; with none, only what is
    /// loud after any programme is a burst.
    fn limits(&self) -> [f64; 16] {
        if self.held == 0 {
            return [LOUD; 16];
        }
        let mut most = [self
            .all
            .iter()
            .fold(0f32, |most, (peak, _)| most.max(*peak)); 16];
        for (peaks, _) in &self.each {
            for (most, peak) in most.iter_mut().zip(peaks) {
                *most = most.max(*peak);
            }
        }
        most.map(|peak| f64::from(peak).max(FLOOR) * RISE)
    }
}

/// Notes the stretch that is `open` in `list`, if one is.
fn list_open(open: &mut Option<(Suspect, [f64; 16])>, list: &mut SuspectList) {
    if let Some((place, _)) = open.take() {
        list.push(place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const UNIT: usize = 40;

    fn flat(value: i32) -> Vec<[i32; 16]> {
        vec![[value; 16]; UNIT]
    }

    /// Gives units to a guard and keeps what it writes.
    struct Run {
        guard: Guard,
        list: SuspectList,
        out: Vec<[i32; 16]>,
        vouched: bool,
    }

    impl Run {
        fn new(on: OnBurst, reach: Reach) -> Self {
            let mut guard = Guard::new(on);
            guard.reach = reach;
            Self {
                guard,
                list: SuspectList::default(),
                out: Vec::new(),
                vouched: false,
            }
        }

        fn unit(&mut self, pcm: &[[i32; 16]], lost_before: bool, suspect: bool) {
            self.heard(pcm, lost_before, suspect, false);
        }

        fn heard(&mut self, pcm: &[[i32; 16]], lost_before: bool, suspect: bool, concealed: bool) {
            let heard = Heard {
                lost_before,
                suspect,
                concealed,
                byte_offset: 7,
                sample: self.out.len() as u64,
                rate: RATE,
                sound: self.vouched,
            };
            let got = self.guard.take(pcm, 2, None, heard, &mut self.list);
            self.out.extend_from_slice(got);
        }

        fn sound(&mut self, value: i32, units: usize) {
            for _ in 0..units {
                self.unit(&flat(value), false, false);
            }
        }

        /// The first unit after a loss, and whether it was muted.
        fn mutes(&mut self, value: i32) -> bool {
            self.unit(&flat(value), true, true);
            self.out.last().unwrap()[..2] == [0; 2]
        }
    }

    fn db(db: f64) -> i32 {
        (FULL * 10f64.powf(db / 20.0)).round() as i32
    }

    #[test]
    fn a_burst_is_muted_from_its_unit_to_the_restart_with_a_fade_at_each_end() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 700);
        run.unit(&flat(-19_000), true, true);
        run.unit(&flat(21_000), false, true);
        run.unit(&flat(5), false, true);
        run.unit(&flat(8_000), false, false);
        run.unit(&flat(8_001), false, false);
        let at = 701 * UNIT;
        // 5.6 dB over what was before is not a burst
        assert_eq!(run.out[at - UNIT..at], flat(-19_000));
        // from the last row written down to silence in 32 samples
        let down = &run.out[at..at + 32];
        assert!(down[0][0] < -18_900 && down[0][0] > -19_000, "{down:?}");
        assert!(down.windows(2).all(|w| w[0][0] < w[1][0]), "{down:?}");
        assert_eq!(down[15][0], -9_500);
        assert_eq!(down[31][0], 0);
        let up = at + 2 * UNIT;
        assert!(run.out[at + 32..up].iter().all(|row| *row == [0; 16]));
        // and up to the sound of the restart header in as many
        let rise = &run.out[up..up + 32];
        assert!(rise.windows(2).all(|w| w[0][0] < w[1][0]), "{rise:?}");
        assert_eq!((rise[15][0], rise[31][0]), (4_000, 8_000));
        assert_eq!(run.out[up + 32..up + UNIT], flat(8_000)[32..]);
        assert_eq!(run.out[up + UNIT..], flat(8_001));
        let place = Suspect {
            byte_offset: 7,
            sample: Some(700 * UNIT as u64),
            samples: 3 * UNIT as u64,
            peak: Some(21_000),
            muted: Some(Muted {
                sample: at as u64,
                samples: 2 * UNIT as u64,
                channels: 2,
            }),
            sound: false,
        };
        assert_eq!(run.list.kept(), [place]);
        assert_eq!(run.list.muted(), 2 * UNIT as u64);
        assert_eq!(run.guard.still_open(), None);
    }

    #[test]
    fn a_burst_is_6_db_over_the_half_second_before_or_minus_1_dbfs() {
        for (before, value, burst) in [
            (db(-40.0), db(-34.0) - 20, false),
            (db(-40.0), db(-34.0) + 20, true),
            // under the floor every programme counts as one of -60 dBFS
            (0, db(-54.0) - 20, false),
            (0, db(-54.0) + 20, true),
            (db(-80.0), db(-54.0) - 20, false),
            // -1 dBFS is a burst after any programme
            (db(-2.0), db(-1.0) - 20, false),
            (db(-2.0), db(-1.0) + 20, true),
            (db(-2.0), i32::MIN, true),
        ] {
            let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
            run.sound(before, 700);
            assert_eq!(run.mutes(value), burst, "{value} after {before}");
        }
        // what is held to is the half second before, and no more
        for reach in [Reach::Presentation, Reach::Channel] {
            let after = |units| {
                let mut run = Run::new(OnBurst::Mute, reach);
                run.sound(100_000, 1);
                run.sound(10_000, units);
                run.mutes(150_000)
            };
            assert!(!after(599));
            assert!(after(600));
        }
    }

    #[test]
    fn with_less_than_half_a_second_before_the_loss_there_is_less_to_hold_to() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(100_000, 1);
        assert!(!run.mutes(190_000));
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(100_000, 1);
        assert!(run.mutes(210_000));
        // silence that stands in for damage says nothing of the programme
        let none = |value| {
            let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
            run.heard(&flat(0), false, false, true);
            run.mutes(value)
        };
        assert!(!none(db(-1.5)));
        assert!(none(db(-0.5)));
        // nor does a programme of other channels
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(100, 700);
        run.guard.change(&mut run.list);
        assert!(!run.mutes(db(-1.5)));
    }

    #[test]
    fn a_change_of_the_channels_ends_the_stretch_and_the_muting() {
        for reach in [Reach::Channel, Reach::Presentation] {
            let mut run = Run::new(OnBurst::Mute, reach);
            run.sound(10_000, 2);
            assert!(run.mutes(30_000));
            run.guard.change(&mut run.list);
            assert_eq!((run.list.count(), run.guard.still_open()), (1, None));
            run.guard.reach = reach;
            run.sound(9_000, 1);
            assert_eq!(run.out[3 * UNIT..], flat(9_000));
            assert_eq!(run.list.count(), 1);
        }
    }

    #[test]
    fn a_unit_without_samples_begins_a_stretch_and_ends_one() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 2);
        run.unit(&[], true, true);
        run.unit(&flat(30_000), false, true);
        assert_eq!(run.out.last(), Some(&[0; 16]));
        run.unit(&[], false, false);
        assert_eq!((run.list.count(), run.list.muted()), (1, UNIT as u64));
        run.sound(10_000, 1);
        assert_eq!(run.out[3 * UNIT + 31..], flat(10_000)[31..]);
        assert_eq!(run.list.count(), 1);
    }

    #[test]
    fn a_fade_goes_on_over_units_shorter_than_it() {
        let whole = |units: &[usize]| {
            let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
            run.sound(10_000, 2);
            for (n, suspect) in [(true, true), (false, false)] {
                for (k, len) in units.iter().enumerate() {
                    let value = if suspect { 30_000 } else { 9_000 };
                    let first = n && k == 0;
                    run.unit(&flat(value)[..*len], first, suspect);
                }
            }
            run.out
        };
        let want = whole(&[UNIT]);
        assert_eq!(whole(&[10, 10, 11, 9]), want);
        assert_eq!(whole(&[1; UNIT]), want);
        // the stretch ends while the sound still goes down: it comes back
        // from where it is
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 2);
        run.unit(&flat(30_000)[..12], true, true);
        run.sound(10_000, 1);
        let out: Vec<i32> = run.out[2 * UNIT..].iter().map(|row| row[0]).collect();
        let (down, up) = out.split_at(12);
        assert!(down.windows(2).all(|w| w[0] > w[1]), "{down:?}");
        assert!(up[0] > down[11] && up[0] - down[11] < 700, "{out:?}");
        assert_eq!((up[19], up[20]), (10_000, 10_000));
        // a second burst goes down as the first did
        run.unit(&flat(30_000)[..12], true, true);
        assert!(
            run.out
                .iter()
                .rev()
                .take(12)
                .rev()
                .map(|row| row[0])
                .eq(down.iter().copied())
        );
    }

    #[test]
    fn a_burst_after_silence_fades_down_from_it() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 2);
        run.guard.silence();
        assert!(run.mutes(30_000));
        assert_eq!(run.out[2 * UNIT..], flat(0));
    }

    #[test]
    fn what_is_vouched_for_is_told_and_written_as_it_is() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 1);
        run.vouched = true;
        run.unit(&flat(i32::MAX), true, true);
        run.unit(&flat(200_000), false, true);
        run.vouched = false;
        run.sound(10_000, 1);
        assert_eq!(run.out[UNIT..2 * UNIT], flat(i32::MAX));
        assert_eq!(run.out[2 * UNIT..3 * UNIT], flat(200_000));
        assert_eq!(run.out[3 * UNIT..], flat(10_000));
        assert!(run.list.is_sound());
        let place = run.list.kept()[0];
        assert_eq!((place.sound, place.muted), (true, None));
        assert_eq!(place.to_json()["sound"], true);
        assert_eq!(
            place.to_string(),
            "access units seem to be missing right before byte 7 (output sample 40); the 80 \
             samples from there to the next restart header are sound: the lossless check of that \
             header holds over them, decoded peak +48.2 dBFS"
        );
        // it is held to as what came before it is, and one that is not
        // vouched for leaves the output in doubt
        assert!(!run.mutes(db(-1.5)));
        run.sound(1, 1);
        assert!(!run.list.is_sound());
    }

    #[test]
    fn an_object_is_muted_alone_and_held_to_its_own_peak() {
        let row = |a, b| {
            let mut row = [0; 16];
            (row[0], row[1]) = (a, b);
            vec![row; UNIT]
        };
        for reach in [Reach::Channel, Reach::Presentation] {
            let alone = reach == Reach::Channel;
            let mut run = Run::new(OnBurst::Mute, reach);
            for _ in 0..700 {
                run.unit(&row(500_000, 10_000), false, false);
            }
            // a burst of the second object under the peak of the first
            run.unit(&row(500_000, 100_000), true, true);
            let last = *run.out.last().unwrap();
            assert_eq!((last[0], last[1] == 0), (500_000, alone));
            // the first goes later, and the second stays
            run.unit(&row(2_000_000, 0), false, true);
            assert_eq!(run.out.last(), Some(&[0; 16]));
            let still = run.guard.still_open().unwrap().muted.unwrap();
            assert_eq!(still.channels, 2);
            run.unit(&row(400, 300), false, false);
            assert_eq!(run.out[run.out.len() - UNIT + 32..], row(400, 300)[32..]);
        }
    }

    #[test]
    fn every_loss_is_a_place_and_the_first_says_what_is_loud() {
        let mut run = Run::new(OnBurst::Mute, Reach::Presentation);
        run.sound(10_000, 700);
        run.unit(&flat(18_000), true, true);
        run.unit(&flat(30_000), true, true);
        run.unit(&flat(5), true, true);
        run.unit(&flat(5), false, true);
        let open = run.guard.still_open().unwrap();
        assert_eq!((open.samples, open.muted.unwrap().samples), (80, 80));
        run.sound(9_000, 1);
        let muted: Vec<_> = run.list.kept().iter().map(|p| p.muted.is_some()).collect();
        assert_eq!(muted, [false, true, true]);
        assert_eq!((run.list.count(), run.list.muted()), (3, 120));
    }

    #[test]
    fn kept_bursts_are_told_and_written_as_they_are() {
        let mut run = Run::new(OnBurst::Keep, Reach::Presentation);
        run.sound(10_000, 2);
        run.unit(&flat(i32::MAX), true, true);
        run.sound(10_000, 1);
        assert_eq!(run.out[2 * UNIT..3 * UNIT], flat(i32::MAX));
        assert_eq!(run.out[3 * UNIT..], flat(10_000));
        // a peak over 24 bits is rounded to seven digits
        assert_eq!(run.list.kept()[0].peak, Some(1 << 31));
        assert_eq!(run.list.kept()[0].muted, None);
    }

    #[test]
    fn the_list_counts_what_it_does_not_keep() {
        let mut list = SuspectList::default();
        let muted = Some(Muted {
            sample: 0,
            samples: 2,
            channels: 1,
        });
        for n in 0..300 {
            list.push(Suspect {
                byte_offset: n,
                sample: Some(n),
                samples: 3,
                peak: Some(8_388_608),
                muted,
                sound: false,
            });
        }
        let json = list.to_json();
        assert_eq!(
            (&json["count"], &json["muted_samples"]),
            (&json!(300), &json!(600))
        );
        assert_eq!(json["places"].as_array().unwrap().len(), MISSING_LISTED);
        let mut said = Vec::new();
        list.print(&mut said).unwrap();
        let said = String::from_utf8(said).unwrap();
        assert_eq!(said.lines().count(), SAID + 1);
        assert_eq!(
            said.lines().next().unwrap(),
            "suspect: access units are missing right before byte 0 (output sample 0); the 3 \
             samples from there to the next restart header rest on them and may be wrong; 1 \
             channel muted from sample 0 on, decoded peak +0.0 dBFS"
        );
        assert!(said.ends_with("suspect: 280 more places\n"), "{said}");
    }

    #[test]
    fn the_peak_of_every_channel_counts() {
        const LEAST: i32 = -(1 << 23);
        for channels in 1..=16 {
            for c in 0..channels {
                for v in [LEAST, LEAST + 1, -1, 1, (1 << 23) - 1] {
                    let mut rows = [[0; 16]; 3];
                    rows[1][c] = v;
                    let mut want = [0; 16];
                    want[c] = v.unsigned_abs();
                    assert_eq!(
                        peaks(&rows, channels),
                        want.map(|v| v as f32),
                        "{channels} {c} {v}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_fade_takes_as_long_at_every_rate() {
        for rate in [44_100, 48_000, 88_200, 96_000, 176_400, 192_000] {
            let base = if rate % 44_100 == 0 { 44_100 } else { 48_000 };
            assert_eq!(fade(rate), (32 * rate / base) as usize, "{rate}");
        }
    }

    #[test]
    fn the_headers_alone_find_the_same_places() {
        let mut places = Places::default();
        let at = |n: u64| (n, Some(n * 10));
        places.take(true, 0b01, 0b11, at(0), 40); // a restart header: no evidence
        places.take(true, 0b100, 0b11, at(0), 40); // nor in another presentation
        places.take(true, 0, 0b11, at(1), 40);
        places.pass(40);
        places.take(false, 0b01, 0b11, at(2), 40); // one of two substreams
        places.take(false, 0b10, 0b11, at(3), 40);
        places.take(true, 0, 0b11, at(4), 40);
        let list = places.end();
        let told: Vec<_> = list
            .kept()
            .iter()
            .map(|p| (p.byte_offset, p.samples))
            .collect();
        assert_eq!(told, [(1, 120), (4, 40)]);
        assert_eq!(list.kept()[0].sample, Some(10));
        // another configuration may not have the substreams waited for
        places.close();
        places.take(false, 0b01, 0b01, at(5), 40);
        places.take(true, 0, 0b01, at(6), 40);
        places.take(false, 0b01, 0b01, at(7), 40);
        assert_eq!(
            places.end().kept()[1..],
            [
                list.kept()[1],
                Suspect {
                    byte_offset: 6,
                    sample: Some(60),
                    ..list.kept()[1]
                }
            ]
        );
        assert_eq!(
            list.kept()[0].to_json(),
            json!({"byte_offset": 1, "sample": 10, "samples": 120})
        );
    }
}
