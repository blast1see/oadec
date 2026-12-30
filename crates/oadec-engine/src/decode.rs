//! `oadec decode`: PCM output of one presentation, and the decode session that
//! `compare` shares.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use oadec_bits::{CRC8_SUBSTREAM, CRC8_SUBSTREAM_INIT, xor_bytes};
use oadec_truehd::segment::PARITY_XOR;
use oadec_truehd::{
    AccessUnit, ChannelLabel, DecodeStats, Decoder, DirectoryEntry, OnConfigChange, StreamConfig,
    Unit,
};

use crate::burst::{Guard, Heard, OnBurst, Reach, SuspectList};
use crate::fill::{NOT_KNOWN, Restarts};
use crate::input;
use crate::integrity::{Findings, Missing, Verdict};
use crate::missing::{self, MissingList};
use crate::output::carrying;
use crate::source::Source;
use crate::threads::{self, Ahead, Sections};
use crate::vouch::{Ear, Lookout};

/// Output container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Headerless interleaved 24-bit little-endian PCM.
    Pcm,
    /// 24-bit WAVE (format extensible); RF64 once it passes 4 GiB.
    Wav,
    /// Dolby Atmos Master Format set (`.atmos`, `.atmos.metadata`, `.atmos.audio`),
    /// object presentation only; the output path is the base name.
    Damf,
    /// ADM BWF (Broadcast Wave with axml/chna/dbmd chunks), object presentation
    /// only; the output path is the base name (`.wav` is appended).
    Adm,
    /// Core Audio Format of the samples (`crate::output`).
    Caf,
    /// Sony Wave64 of the samples, whose sizes are 64 bits wide.
    W64,
}

impl Format {
    /// The container of a decode to samples in this format; `None` for the
    /// object outputs.
    #[must_use]
    pub const fn container(self) -> Option<crate::output::Container> {
        use crate::output::Container;
        match self {
            Self::Pcm => Some(Container::Pcm),
            Self::Wav => Some(Container::Wav),
            Self::Caf => Some(Container::Caf),
            Self::W64 => Some(Container::W64),
            Self::Damf | Self::Adm => None,
        }
    }

    /// Whether the format is an object output.
    #[must_use]
    pub const fn is_objects(self) -> bool {
        matches!(self, Self::Damf | Self::Adm)
    }
}

/// What a TrueHD decode does with an access unit it cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    /// Write a unit of silence in its place and go on: the substreams it
    /// damaged stay silent until their next restart header, and a stretch
    /// the extractor passed over is filled with the silence it lost, so
    /// everything after it stays where it belongs in time.
    Conceal,
    /// End the decode there (exit 2), and pass over a gap, which leaves the
    /// output that much shorter.
    Stop,
}

/// What concealment did over a decode.
#[derive(Debug, Clone, Default)]
pub struct Concealment {
    /// Access units of silence that stood in for damage.
    pub units: u64,
    /// Samples of that silence.
    pub samples: u64,
    /// Runs of consecutive concealed access units.
    pub regions: u64,
    /// The first: its access unit, the output sample it begins at, and the
    /// fault that started it.
    pub first: Option<(u64, u64, String)>,
    /// Gaps filled with the silence they lost, and its samples.
    pub gaps_filled: u64,
    /// Samples of that silence.
    pub gap_samples: u64,
    /// Gaps left as they were: byte offset, bytes, and why.
    pub gaps_unfilled: Vec<(u64, u64, &'static str)>,
    /// Where the clocks or the skipped bytes show that access units are
    /// missing, filled or not.
    pub missing: MissingList,
    /// The stretches that rest on access units which are missing, and what
    /// was muted of them.
    pub suspect: SuspectList,
    in_region: bool,
    /// The clock does not run on from a region to the unit after it: the last
    /// unit concealed can be the last of a stream, which can be shorter than
    /// the silence for it.
    ends_in_region: bool,
}

/// The samples a gap of `bytes` took, from the output clock's jump at the
/// restart header after it (`delta`). The clock counts modulo 65 536 samples,
/// so its answer is taken only where the bytes the gap skipped, at the
/// stream's average unit size, put the loss well inside one wrap -- under
/// half of one even if they underestimate it twice over -- and agree with the
/// clock within that factor (or two units). A longer gap's length is not
/// known, and `None` says so.
#[must_use]
pub fn gap_samples(
    delta: u16,
    bytes: u64,
    average_unit_bytes: f64,
    samples_per_unit: u32,
) -> Option<u64> {
    if average_unit_bytes.is_nan() || average_unit_bytes <= 0.0 {
        return None;
    }
    let estimate = bytes as f64 / average_unit_bytes * f64::from(samples_per_unit);
    let slack = estimate.max(2.0 * f64::from(samples_per_unit));
    let clock = f64::from(delta);
    (2.0 * estimate < 65_536.0 && (clock - estimate).abs() <= slack).then_some(u64::from(delta))
}

/// Channel order of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// WAVE / FFmpeg order (front pair, centre, LFE, back pair, side pair, ...).
    Interchange,
    /// The order of the stream itself (front pair, centre, LFE, side pair, ...).
    Stream,
}

/// One decoded access unit, ready to be written.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// Output rows in stream channel order.
    pub pcm: &'a [[i32; 16]],
    /// Output channels.
    pub channels: usize,
    /// `order[k]` is the stream channel written at output position `k`.
    pub order: &'a [usize],
    /// Labels of the stream channels that have one, in stream order; the
    /// channels after them are objects.
    pub labels: &'a [ChannelLabel],
    /// Sampling frequency in Hz.
    pub sampling_frequency: u32,
    /// WAVE channel mask of the output: zero unless it names every channel in
    /// the order written (see [`wave_channel_mask`]).
    pub channel_mask: u32,
    /// Why the mask is zero, when it is; printed by the paths that write one.
    pub mask_warning: Option<&'a str>,
    /// Samples of silence to write before `pcm`: what a gap before this
    /// access unit took ([`OnError::Conceal`]).
    pub lead_silence: usize,
    /// The access unit carries a change of configuration the session
    /// followed ([`Session::follow_changes`]): what comes from it on is
    /// shaped as this frame says, and not as the frames before it.
    pub changed: bool,
}

impl Frame<'_> {
    /// The names of the channels in the order written, as the summary
    /// prints them (`L`, ..., `obj1`, ...).
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.order
            .iter()
            .map(|&i| channel_name(self.labels, i))
            .collect()
    }

    /// The WAVE speaker bit of each channel written, as a mask: zero for a
    /// label WAVE has no bit for, and for an object.
    #[must_use]
    pub fn masks(&self) -> Vec<u32> {
        self.order
            .iter()
            .map(|&i| {
                self.labels
                    .get(i)
                    .and_then(|l| l.wave_bit())
                    .map_or(0, |b| 1 << b)
            })
            .collect()
    }

    /// What an output of the frame warns of before its samples: why its
    /// mask is zero, where it is; or, `split` into a file of each channel,
    /// the channels whose files carry no speaker bit
    /// ([`crate::output::split_mask_warning`]).
    #[must_use]
    pub fn mask_warning_of(&self, split: bool) -> Option<String> {
        if split {
            crate::output::split_mask_warning(&self.names(), &self.masks())
        } else {
            self.mask_warning.map(str::to_string)
        }
    }
}

/// What a decode makes of each access unit its decoder decoded: the silence
/// a gap took, what concealment did, the duplicates dropped, and the order
/// and the WAVE mask of the channels written. A [`Session`] has one, and a
/// decode of every presentation in one pass one a presentation, so that the
/// two cannot make different things of the same unit.
#[derive(Debug)]
pub struct Shaper {
    order_kind: Order,
    order: Vec<usize>,
    /// WAVE channel mask of the output order.
    mask: u32,
    /// Why the mask is zero, when it is.
    mask_warning: Option<String>,
    /// Labels of the output channels in stream order (bed channels only for the
    /// object presentation).
    pub labels: Vec<ChannelLabel>,
    /// Sampling frequency in Hz.
    pub sampling_frequency: u32,
    /// Access units dropped as duplicates.
    pub duplicates_dropped: u64,
    /// Samples a 24-bit writer had to saturate (counted by the PCM and WAVE
    /// path, which is the one that writes the decoder's samples as they are).
    pub clipped: u64,
    /// What to do with an access unit that cannot be read.
    on_error: OnError,
    /// What concealment did.
    pub concealment: Concealment,
    /// Told to fill what the clock alone shows is missing
    /// ([`Session::fill_missing`]), and what says that it may.
    fill: Option<Restarts>,
    /// Samples handed out so far, silence included: where the next unit
    /// begins in the output.
    position: u64,
    /// Bytes and access units decoded, for the average unit size a gap is
    /// measured with.
    bytes_seen: u64,
    units_seen: u64,
    /// Finds what follows access units that are missing, and mutes it.
    guard: Guard,
    /// The unit is of a stretch whose lossless check holds ([`Lookout`]).
    pub(crate) sound: bool,
}

impl Shaper {
    /// What a session makes of the access units of a presentation, written
    /// in `order_kind`, with `on_error` saying whether a unit that could not
    /// be read was concealed.
    #[must_use]
    pub fn new(order_kind: Order, on_error: OnError) -> Self {
        Self {
            order_kind,
            order: Vec::new(),
            mask: 0,
            mask_warning: None,
            labels: Vec::new(),
            sampling_frequency: 0,
            duplicates_dropped: 0,
            clipped: 0,
            on_error,
            concealment: Concealment::default(),
            fill: None,
            position: 0,
            bytes_seen: 0,
            units_seen: 0,
            guard: Guard::new(OnBurst::Keep),
            sound: false,
        }
    }

    /// See [`Session::on_burst`].
    pub fn on_burst(&mut self, mode: OnBurst) {
        self.guard.on = mode;
    }

    /// See [`Session::fill_missing`].
    pub fn fill_missing(&mut self, on: bool) {
        self.fill = on.then(Restarts::default);
    }

    /// The frame of access unit `unit`, the `index`-th the decoder decoded,
    /// whose samples are `decoded`, concealing `fault` if it is not `None`;
    /// `None` for a duplicate that is dropped. `changed` says that the unit
    /// carries a change of configuration that was followed.
    pub fn shape<'a>(
        &'a mut self,
        unit: &Unit,
        index: u64,
        samples_per_unit: u32,
        decoded: oadec_truehd::Decoded<'a>,
        fault: Option<&dyn std::fmt::Display>,
        changed: bool,
    ) -> Option<Frame<'a>> {
        let sampling_frequency = self.sampling_frequency;
        let average = if self.units_seen > 0 {
            self.bytes_seen as f64 / self.units_seen as f64
        } else {
            0.0
        };
        // a stretch the extractor passed over: the silence it took goes
        // before this unit, when the clocks say how much that was. Before the
        // first unit of the decode nothing was lost from the output.
        let mut lead_silence = 0usize;
        if self.on_error == OnError::Conceal
            && index > 0
            && let Some(gap) = unit.gap_before
        {
            let c = &mut self.concealment;
            match decoded
                .output_delta
                .map(|d| gap_samples(d, gap.bytes, average, samples_per_unit))
            {
                Some(Some(0)) => {}
                Some(Some(n)) => {
                    lead_silence = n as usize;
                    c.gaps_filled += 1;
                    c.gap_samples += n;
                }
                Some(None) => c.gaps_unfilled.push((
                    gap.offset,
                    gap.bytes,
                    "the clock gives its length only modulo 65 536 samples, and the bytes it skipped do not settle which",
                )),
                None => c.gaps_unfilled.push((
                    gap.offset,
                    gap.bytes,
                    "the access unit after it does not restart the presentation",
                )),
            }
        }
        let lack = (index > 0)
            .then(|| {
                missing::before_unit(
                    unit.gap_before.map(|gap| gap.bytes),
                    decoded.output_delta,
                    decoded.branch,
                    average,
                    samples_per_unit,
                )
            })
            .flatten();
        let mut unfilled = None;
        if let Some(restarts) = &mut self.fill {
            if changed {
                restarts.change();
            }
            // what bytes were skipped for is filled above, or is not
            let samples = lack
                .and_then(|(samples, _)| samples)
                .filter(|_| unit.gap_before.is_none());
            let borne_out = restarts.unit(
                decoded.output_delta,
                decoded.concealed,
                samples.map(|n| n / u64::from(samples_per_unit)),
            );
            match (samples, borne_out) {
                (Some(n), Ok(())) => {
                    lead_silence = n as usize;
                    self.concealment.gaps_filled += 1;
                    self.concealment.gap_samples += n;
                }
                (Some(_), Err(why)) => unfilled = Some(why),
                (None, _) if lead_silence == 0 => unfilled = Some(NOT_KNOWN),
                (None, _) => {}
            }
        }
        if let Some((samples, basis)) = lack {
            self.concealment.missing.push(Missing {
                byte_offset: unit.offset,
                sample: Some(self.position + lead_silence as u64),
                samples,
                filled: lead_silence > 0 && samples.is_some(),
                unfilled,
                basis,
            });
        }
        if fault.is_none() && !decoded.concealed {
            self.bytes_seen += unit.bytes.len() as u64;
            self.units_seen += 1;
        }
        let c = &mut self.concealment;
        if decoded.concealed {
            c.units += 1;
            c.samples += decoded.pcm.len() as u64;
            if !c.in_region {
                c.in_region = true;
                c.regions += 1;
                if c.first.is_none() {
                    let why = fault.map_or_else(
                        || "a substream waiting for its restart header".to_string(),
                        ToString::to_string,
                    );
                    c.first = Some((index, self.position + lead_silence as u64, why));
                }
            }
        } else {
            c.ends_in_region |= c.in_region && decoded.output_delta != Some(0);
            c.in_region = false;
        }
        if decoded.duplicate {
            self.duplicates_dropped += 1;
            if lead_silence == 0 {
                return None;
            }
        }
        let pcm = if decoded.duplicate {
            &decoded.pcm[..0]
        } else {
            decoded.pcm
        };
        let heard = Heard {
            lost_before: decoded.lost_before,
            suspect: decoded.suspect,
            concealed: decoded.concealed,
            sound: self.sound,
            byte_offset: unit.offset,
            sample: self.position + lead_silence as u64,
            rate: sampling_frequency,
        };
        if changed {
            self.guard.change(&mut self.concealment.suspect);
        }
        if lead_silence > 0 {
            self.guard.silence();
        }
        self.guard.reach = Reach::of(decoded.channels, self.labels.len());
        let suspect = &mut self.concealment.suspect;
        let pcm = self
            .guard
            .take(pcm, decoded.channels, decoded.peaks, heard, suspect);
        self.position += (lead_silence + pcm.len()) as u64;
        if self.order.len() != decoded.channels {
            self.order = match self.order_kind {
                Order::Interchange => {
                    ChannelLabel::interchange_order(&self.labels, decoded.channels)
                }
                Order::Stream => (0..decoded.channels).collect(),
            };
            (self.mask, self.mask_warning) = wave_channel_mask(&self.labels, &self.order);
        }
        Some(Frame {
            pcm,
            channels: decoded.channels,
            order: &self.order,
            labels: &self.labels,
            sampling_frequency,
            channel_mask: self.mask,
            mask_warning: self.mask_warning.as_deref(),
            lead_silence,
            changed,
        })
    }
}

/// A decoder plus the bookkeeping the commands share.
#[derive(Debug)]
pub struct Session {
    presentation: usize,
    keep_duplicates: bool,
    /// Where the output is asked to begin, in seconds. The decode starts at the
    /// first access unit at or after it that carries a major sync, which is a
    /// clean entry point: applying a restart header clears the filter history of
    /// every substream, so what is written is the tail of a full decode.
    start_seconds: Option<f64>,
    /// Stream configuration while skipping: an access unit without a major sync
    /// cannot be parsed without it, and the units before the start are parsed
    /// only to see whether they carry one.
    skip_config: Option<oadec_truehd::StreamConfig>,
    /// Access units swallowed before the start, and the sample they cover.
    skipped_units: u64,
    skipped_samples: u64,
    /// The units among them that a decode from the first drops as repeated,
    /// and the segments of the last unit, which tell the next one.
    skipped_repeats: u64,
    skipped_segments: Vec<Vec<u8>>,
    /// Where the decode actually began, once it has.
    pub started_at_sample: Option<u64>,
    /// The stream's own rate, read from the first major sync. A start that is
    /// never reached turns the swallowed count into the length of the stream.
    skip_per_unit: u64,
    skip_rate: u32,
    decoder: Option<Decoder>,
    /// What is made of each access unit the decoder decodes.
    pub shaper: Shaper,
    /// A change of configuration is followed, not stopped at.
    follow: bool,
    /// What changed at the last access unit, when it carried a change the
    /// session followed.
    pub last_change: Option<&'static str>,
    /// A change carried by a unit that wrote nothing -- a duplicate that was
    /// dropped -- which the next unit written begins with.
    pending_change: Option<&'static str>,
    /// The last major sync of a session that follows changes: what labels
    /// the channels of a change of them that a restart header makes.
    sync: Option<oadec_truehd::MajorSync>,
    /// The presentation is not in the configuration of the stream now: a
    /// change took it away, and none has brought it back yet.
    pub gone: bool,
    /// What is read of the units to come, in a decode on threads
    /// ([`crate::threads`]).
    ahead: Option<Ahead>,
    /// The decode has ended before the stream does.
    pub(crate) over: bool,
}

/// The substream whose matrices make presentation `p` of `config`: the
/// presentation itself, or the one it is a copy of.
pub(crate) fn source_of(config: &oadec_truehd::StreamConfig, p: usize) -> usize {
    match config.presentations.kind(p) {
        oadec_truehd::PresentationKind::CopyOf(i) => i,
        _ => p,
    }
}

/// Whether the parity and the checksum of a substream segment hold, where it
/// has them.
pub(crate) fn segment_checks(segment: &[u8], crc_present: bool) -> bool {
    if !crc_present {
        return true;
    }
    let Some((body, &[parity, crc])) = segment.split_last_chunk::<2>() else {
        return false;
    };
    (xor_bytes(body) ^ PARITY_XOR == parity)
        && CRC8_SUBSTREAM.update_bytes(CRC8_SUBSTREAM_INIT, body) == crc
}

impl Session {
    /// Creates a session for `presentation`.
    #[must_use]
    pub fn new(presentation: usize, keep_duplicates: bool, order_kind: Order) -> Self {
        Self {
            presentation,
            keep_duplicates,
            start_seconds: None,
            skip_config: None,
            skipped_units: 0,
            skipped_samples: 0,
            skipped_repeats: 0,
            skipped_segments: Vec::new(),
            started_at_sample: None,
            skip_per_unit: 0,
            skip_rate: 0,
            decoder: None,
            shaper: Shaper::new(order_kind, OnError::Stop),
            follow: false,
            last_change: None,
            pending_change: None,
            sync: None,
            gone: false,
            ahead: None,
            over: false,
        }
    }

    /// Takes what `ahead` has of the units to come.
    pub(crate) fn take_from(&mut self, mut ahead: Ahead) {
        ahead.idle(self.start_seconds.is_some());
        self.ahead = Some(ahead);
    }

    /// Follows a change of configuration at a major sync instead of
    /// stopping at it ([`OnConfigChange::Continue`]): the unit that carries
    /// the change is decoded with the new configuration and its frame says
    /// so ([`Frame::changed`]); while the presentation is not in the
    /// configuration nothing is decoded and [`Session::gone`] is set.
    pub fn follow_changes(&mut self) {
        self.follow = true;
    }

    /// Sets what to do with an access unit that cannot be read; a session
    /// stops at one unless told to conceal it.
    pub fn on_error(&mut self, mode: OnError) {
        self.shaper.on_error = mode;
    }

    /// Fills with silence what the clock of the stream shows is missing
    /// where no bytes were skipped, as well, if the distance between restart
    /// headers bears its length out (`docs/truehd.md`, *Filling what is
    /// missing*). For a session that conceals.
    pub fn fill_missing(&mut self, on: bool) {
        self.shaper.fill_missing(on);
    }

    /// Sets what to do with a burst after access units that are missing; a
    /// session keeps it unless told to mute it.
    pub fn on_burst(&mut self, mode: OnBurst) {
        self.shaper.on_burst(mode);
    }

    /// Asks the decode to begin `seconds` into the stream, at the first access
    /// unit at or after it that carries a major sync.
    pub fn start_at(&mut self, seconds: f64) {
        self.start_seconds = Some(seconds);
    }

    /// What to say when a start was asked for and never reached.
    ///
    /// Every access unit was swallowed and nothing was decoded, which otherwise
    /// reads as "no access unit found" -- true of an empty or unframed file,
    /// false here, where the file is full of them and the time asked for simply
    /// does not exist. `None` when a start was not asked for, when one was
    /// reached, or when the file really carried nothing.
    pub fn start_never_reached(&self) -> Option<String> {
        let seconds = self.start_seconds?;
        if self.started_at_sample.is_some() || self.skipped_units == 0 {
            return None;
        }
        let units = self.skipped_units;
        if self.skip_rate == 0 || self.skip_per_unit == 0 {
            return Some(format!(
                "--start {seconds} s is past the end of the stream: all {units} access units were \
                 swallowed and nothing was decoded"
            ));
        }
        let samples = self.samples_skipped(self.skip_per_unit);
        let length = samples as f64 / f64::from(self.skip_rate);
        Some(format!(
            "--start {seconds} s is past the end of the stream, which is {length:.3} s long \
             ({units} access units, {samples} samples)"
        ))
    }

    /// The samples of the units swallowed before the start, in the output of
    /// a decode from the first unit.
    fn samples_skipped(&self, per_unit: u64) -> u64 {
        (self.skipped_units - self.skipped_repeats) * per_unit
    }

    /// Whether a unit before the start is the one before it again, which a
    /// decode from the first unit drops: the segments are the same byte for
    /// byte, and with them the output timing of the presentation's restart
    /// header. One the presentation cannot read is silence and is kept.
    fn repeats_a_skipped_unit(
        &mut self,
        unit: &Unit,
        au: &AccessUnit,
        config: &StreamConfig,
    ) -> bool {
        let segments: Vec<Vec<u8>> = (0..au.directory.len())
            .map(|i| unit.bytes[au.segment_range(i)].to_vec())
            .collect();
        let top = source_of(config, self.presentation);
        let mask = config.presentations.mask(top);
        let entries = || au.directory.iter().enumerate();
        let restarts = entries().any(|(i, entry)| i == top && !entry.restart_nonexistent);
        let reads = |(i, entry): (usize, &DirectoryEntry)| {
            mask & (1 << i) == 0 || segment_checks(&segments[i], entry.crc_present)
        };
        let repeats = !self.keep_duplicates
            && restarts
            && segments == self.skipped_segments
            && entries().all(reads);
        self.skipped_segments = segments;
        repeats
    }

    /// Whether `unit`, the next to decode, is late
    /// ([`Decoder::would_be_late`]).
    pub(crate) fn is_late(&self, unit: &Unit) -> bool {
        let mut decoder = self.decoder.iter();
        !self.over && !self.gone && decoder.any(|decoder| decoder.would_be_late(&unit.bytes))
    }

    /// A copy of the decoder, to read ahead of it.
    pub(crate) fn copy(&self) -> Option<Decoder> {
        self.decoder.clone()
    }

    /// Decodes one access unit; `None` for a dropped duplicate or one before the
    /// requested start.
    ///
    /// A decode that was asked to start part way says where it began, once,
    /// in a line to `remarks`.
    pub fn decode(&mut self, unit: &Unit, remarks: &mut dyn Write) -> Result<Option<Frame<'_>>> {
        if self.decoder.is_none() {
            let (au, cfg) = AccessUnit::parse(&unit.bytes, self.skip_config.as_ref())?;
            if self.start_seconds.is_some() && self.repeats_a_skipped_unit(unit, &au, &cfg) {
                self.skip_config = Some(cfg);
                self.skipped_units += 1;
                self.skipped_repeats += 1;
                return Ok(None);
            }
            self.skip_config = Some(cfg);
            let Some(ms) = &au.major_sync else {
                // Before the start there is nothing to complain about: a stream
                // is entered at a major sync, and the ones before it are
                // swallowed. Only the first unit of a decode that starts at zero
                // has to carry one.
                if self.start_seconds.is_some() {
                    self.skipped_units += 1;
                    return Ok(None);
                }
                bail!("the stream does not start with a major sync");
            };
            // The target is measured from the stream's own rate, which its first
            // major sync declares, so it is known before anything is decoded.
            if let Some(seconds) = self.start_seconds {
                let config = oadec_truehd::StreamConfig::from_major_sync(ms)?;
                let per_unit = config.samples_per_au as u64;
                let target = (seconds * f64::from(config.sampling_frequency)).max(0.0) as u64;
                self.skip_per_unit = per_unit;
                self.skip_rate = config.sampling_frequency;
                self.skipped_samples = self.samples_skipped(per_unit);
                if self.skipped_samples + per_unit <= target {
                    self.skipped_units += 1;
                    return Ok(None);
                }
                self.started_at_sample = Some(self.skipped_samples);
                // The snap forward can be as long as a major sync interval, so
                // the run says what it decoded rather than what was asked for.
                // It says it from `started_at_sample` rather than from the
                // counter beside it: one field is where the decode began, and a
                // second expression for the same thing is one nothing checks.
                let at = self.started_at_sample.unwrap_or_default();
                writeln!(
                    remarks,
                    "starting at sample {at} ({:.3} s), the first major sync at or after --start",
                    at as f64 / f64::from(config.sampling_frequency)
                )?;
            }
            let mut decoder = Decoder::new(ms, self.presentation)?;
            decoder.keep_duplicates(self.keep_duplicates);
            if self.follow {
                decoder.on_config_change(OnConfigChange::Continue);
            }
            self.shaper.labels = ChannelLabel::presentation(ms, decoder.source_presentation());
            self.shaper.sampling_frequency = decoder.config().sampling_frequency;
            if self.follow {
                self.sync = Some(ms.clone());
            }
            self.decoder = Some(decoder);
        }
        self.last_change = None;
        if self.follow
            && let Some(decoder) = &self.decoder
        {
            let sync = if unit.has_major_sync {
                AccessUnit::parse(&unit.bytes, None)
                    .ok()
                    .and_then(|(au, _)| au.major_sync)
            } else {
                None
            };
            if let Some((ms, config, what)) = sync.as_ref().and_then(|ms| {
                let config = oadec_truehd::StreamConfig::from_major_sync(ms).ok()?;
                let what = decoder.config().incompatible_with(&config)?;
                Some((ms, config, what))
            }) {
                // The unit is decoded with the configuration it carries, and its
                // samples are labelled and ordered by it.
                self.shaper.labels =
                    ChannelLabel::presentation(ms, source_of(&config, self.presentation));
                self.shaper.sampling_frequency = config.sampling_frequency;
                self.shaper.order.clear();
                self.last_change = Some(what);
            }
            if sync.is_some() {
                self.sync = sync;
            }
        }
        let decoder = self.decoder.as_mut().expect("decoder created above");
        if let Some(ahead) = &mut self.ahead {
            ahead.idle(false);
            ahead.give(decoder, unit);
        }
        let index = decoder.stats().units;
        let samples_per_unit = u32::from(decoder.config().samples_per_au);
        let source = decoder.source_presentation();
        let decoded = match self.shaper.on_error {
            OnError::Stop => decoder.decode_strictly_following(&unit.bytes),
            OnError::Conceal => decoder.decode_following(&unit.bytes),
        };
        let (decoded, fault) = match decoded {
            Ok(following) => {
                self.gone = false;
                // The channels changed under one configuration (round 8,
                // K10), as the decoding of the unit found: its samples are
                // labelled by the major sync in force and ordered again, as
                // at a change of configuration.
                if self.follow
                    && self.last_change.is_none()
                    && let Some(change) = following.change
                    && (change.what == oadec_truehd::ConfigChange::CHANNEL_COUNT
                        || change.what == oadec_truehd::ConfigChange::CHANNEL_ASSIGNMENT)
                {
                    if let Some(ms) = &self.sync {
                        self.shaper.labels = ChannelLabel::presentation(ms, source);
                    }
                    self.shaper.order.clear();
                    self.last_change = Some(change.what);
                }
                (following.decoded, following.fault)
            }
            // a change took the presentation away: nothing of it is decoded
            // until a change brings it back
            Err(oadec_truehd::Error::PresentationGone { .. }) if self.follow => {
                self.gone = true;
                if let Some(ahead) = &mut self.ahead {
                    ahead.idle(true);
                }
                return Ok(None);
            }
            Err(e) => {
                self.over = true;
                return Err(anyhow::Error::new(e)
                    .context(format!("decoding access unit at byte {}", unit.offset)));
            }
        };
        // a change a dropped duplicate carried begins the next unit written
        match self.last_change {
            Some(_) => self.pending_change = None,
            None => self.last_change = self.pending_change.take(),
        }
        let changed = self.last_change.is_some();
        let frame = self.shaper.shape(
            unit,
            index,
            samples_per_unit,
            decoded,
            fault.as_ref().map(|e| e as &dyn std::fmt::Display),
            changed,
        );
        if frame.is_none() {
            self.pending_change = self.last_change;
        }
        Ok(frame)
    }

    /// Decoder counters.
    #[must_use]
    pub fn stats(&self) -> Option<&DecodeStats> {
        self.decoder.as_ref().map(Decoder::stats)
    }

    /// Output channel labels in output order (objects unlabelled).
    #[must_use]
    pub fn output_labels(&self) -> Vec<String> {
        self.shaper
            .order
            .iter()
            .map(|&i| channel_name(&self.shaper.labels, i))
            .collect()
    }

    /// What the session decoded so far, for the summary a command prints.
    #[must_use]
    pub fn summary(&self) -> Summary {
        self.shaper.summary(self.stats())
    }
}

impl Shaper {
    /// What was made, with the counters `stats` of the decoder that
    /// decoded it, for the summary a command prints.
    #[must_use]
    pub fn summary(&self, stats: Option<&DecodeStats>) -> Summary {
        let mut concealment = self.concealment.clone();
        if let Some(place) = self.guard.still_open() {
            concealment.suspect.push(place);
        }
        Summary {
            stats: stats.cloned(),
            sampling_frequency: self.sampling_frequency,
            channels: self.order.len(),
            duplicates_dropped: self.duplicates_dropped,
            clipped: self.clipped,
            concealment,
            labels: self
                .order
                .iter()
                .map(|&i| channel_name(&self.labels, i))
                .collect(),
        }
    }
}

/// What a session decoded: the counters of its decoder and its own.
#[derive(Debug, Clone)]
pub struct Summary {
    /// The decoder's counters, or `None` when nothing was decoded.
    pub stats: Option<DecodeStats>,
    /// Sampling frequency in Hz.
    pub sampling_frequency: u32,
    /// Channels of the output.
    pub channels: usize,
    /// Access units dropped as duplicates.
    pub duplicates_dropped: u64,
    /// Samples a 24-bit writer had to saturate.
    pub clipped: u64,
    /// What concealment did.
    pub concealment: Concealment,
    /// Labels of the output channels, in the order written.
    pub labels: Vec<String>,
}

/// The name of stream channel `index` in a summary: its label, or `objN` for
/// the unlabelled channels after the labelled ones (the objects).
fn channel_name(labels: &[ChannelLabel], index: usize) -> String {
    labels.get(index).map_or_else(
        || format!("obj{}", index + 1 - labels.len()),
        ToString::to_string,
    )
}

/// The WAVE channel mask of an output whose position `k` carries stream
/// channel `order[k]`, and the warning to print when the mask is zero.
///
/// A `WAVEFORMATEXTENSIBLE` mask assigns its set bits, lowest first, to the
/// channels in the order they are written, so a mask is only true when every
/// channel has a speaker bit and the channels come in bit order. Anything
/// else is written as zero, the format's way of saying the assignment is not
/// stated, which is the rule the E-AC-3 writer follows. The mask used to set
/// the interchange index of every label below 32: presentation 3 wrote its
/// objects under the bed's bits, wide left set bit 31 (`SPEAKER_ALL`), the
/// labels past it fell off, and `--order stream` wrote the 7.1 mask over a
/// side pair where the mask says back.
pub fn wave_channel_mask(labels: &[ChannelLabel], order: &[usize]) -> (u32, Option<String>) {
    let unnamed: Vec<String> = order
        .iter()
        .filter(|&&i| labels.get(i).and_then(|l| l.wave_bit()).is_none())
        .map(|&i| channel_name(labels, i))
        .collect();
    if !unnamed.is_empty() {
        return (
            0,
            Some(format!(
                "WAVE has no channel mask bit for {}; writing an unassigned mask",
                unnamed.join(", ")
            )),
        );
    }
    let bits: Vec<u8> = order.iter().filter_map(|&i| labels[i].wave_bit()).collect();
    if bits.windows(2).any(|w| w[0] >= w[1]) {
        return (
            0,
            Some(
                "the channels are not written in WAVE channel mask order (--order stream); writing an unassigned mask"
                    .to_string(),
            ),
        );
    }
    (bits.iter().fold(0, |m, &b| m | (1 << b)), None)
}

/// Formats a duration in seconds as `h:mm:ss.mmm`.
pub fn format_duration(seconds: f64) -> String {
    let total_ms = (seconds * 1000.0).round() as u64;
    format!(
        "{}:{:02}:{:02}.{:03}",
        total_ms / 3_600_000,
        (total_ms / 60_000) % 60,
        (total_ms / 1000) % 60,
        total_ms % 1000
    )
}

/// The faults a TrueHD pass found, in the form a delivery path reports.
///
/// `verify` reads all of these through `scan::Failures`; a decode used to read
/// one of them. The extractor summary is the part that used to be dropped
/// outright: `for_each_unit` returns it and every caller but `verify` threw it
/// away, so a decode that resynchronised past a corrupt major sync said nothing
/// at all.
///
/// A decode still reads only what its presentation needs, so a substream it
/// leaves out, or object metadata a PCM decode never parses, can be broken while
/// every counter here stays at zero. `stream` is the verdict of `verify` on the
/// same file, and it counts as well.
pub fn truehd_findings(
    pass: &input::PassSummary,
    stats: Option<&DecodeStats>,
    stream: &crate::verify::StreamCheck,
) -> Findings {
    let mut f = Findings::default();
    f.note(
        pass.stats.major_sync_crc_failures,
        "major sync CRC failures",
    );
    f.note(pass.stats.resyncs, "resynchronisations");
    f.note(pass.stats.skipped_bytes, "bytes skipped");
    f.note(
        pass.trailing_bytes,
        "trailing bytes that formed no access unit",
    );
    if let Some(s) = stats {
        f.note(s.lossless_mismatches, "lossless check failures");
        f.note(s.segment_problems, "substream segment problems");
        f.note(s.max_bits_violations, "max_bits violations");
        f.note(s.invalid_branches, "invalid seamless branches");
        f.note(s.extra_header_parity, "extra-data header parity failures");
        f.note(s.extra_truncated, "truncated extra-data blocks");
        f.note(s.extra_evolution_parity, "Evolution parity failures");
        f.note(
            s.extra_padding_nonzero,
            "extra-data blocks with non-zero padding",
        );
        f.note(s.evolution_container_errors, "Evolution container errors");
        f.first_problem(s.first_problem.as_deref());
    }
    if !stream.clean {
        f.note(1, "stream `oadec verify` calls non-conformant");
        f.first_problem(stream.first_problem.as_deref());
    }
    f
}

fn timing_warning_lines(warnings: crate::verify::TimingWarnings) -> impl Iterator<Item = String> {
    warnings.entries().map(|(rule, count)| {
        let noun = if count == 1 { "finding" } else { "findings" };
        format!("warning: {count} {rule} {noun}")
    })
}

pub(crate) fn print_timing_warnings(
    warnings: crate::verify::TimingWarnings,
    err: &mut dyn Write,
) -> io::Result<()> {
    for line in timing_warning_lines(warnings) {
        writeln!(err, "{line}")?;
    }
    Ok(())
}

pub(crate) fn stream_timing(
    scan: &crate::scan::Scan,
    sink: &mut dyn crate::stream::EverySink,
    member: Option<u8>,
) -> Result<()> {
    if let Some(id) = member {
        for line in
            timing_warning_lines(crate::verify::TimingWarnings::from_tally(&scan.diag.tally))
        {
            sink.event(id, &crate::stream::StreamEvent::Remark(line))?;
        }
    }
    Ok(())
}

/// Says what concealment did, on stderr.
pub fn print_concealment(
    c: &Concealment,
    sampling_frequency: u32,
    err: &mut dyn Write,
) -> io::Result<()> {
    let ms = |samples: u64| samples as f64 * 1000.0 / f64::from(sampling_frequency.max(1));
    if c.units > 0 {
        let (unit, at, why) = c.first.clone().unwrap_or_default();
        writeln!(
            err,
            "concealed {} access unit{} with silence ({:.1} ms) in {} region{}; the first at {} (access unit {unit}): {why}",
            c.units,
            if c.units == 1 { "" } else { "s" },
            ms(c.samples),
            c.regions,
            if c.regions == 1 { "" } else { "s" },
            format_duration(at as f64 / f64::from(sampling_frequency.max(1)))
        )?;
    }
    if c.gaps_filled > 0 {
        writeln!(
            err,
            "filled {} gap{} with the {} samples of silence ({:.1} ms) they took",
            c.gaps_filled,
            if c.gaps_filled == 1 { "" } else { "s" },
            c.gap_samples,
            ms(c.gap_samples)
        )?;
    }
    for (offset, bytes, why) in &c.gaps_unfilled {
        writeln!(
            err,
            "left a gap of {bytes} byte{} at byte {offset} unfilled: {why}",
            if *bytes == 1 { "" } else { "s" }
        )?;
    }
    Ok(())
}

/// Notes what concealment did in a verdict: a decode that stood silence in
/// for damage, or filled a gap, did not deliver the stream as it was.
pub fn note_concealment(c: &Concealment, f: &mut Findings) {
    let units = "access units concealed with silence";
    if c.regions == 0 || c.in_region || c.ends_in_region {
        // the last unit can be shorter than the silence for it
        f.note(c.units, units);
    } else {
        f.note_in_place(c.units, units);
    }
    f.note(c.gaps_filled, "gaps filled with silence");
    f.note(c.gaps_unfilled.len() as u64, "gaps left unfilled");
    c.missing.tell(f);
    f.suspect(&c.suspect);
}

/// Prints the decoder summary to stderr.
pub fn print_summary(session: &Summary, elapsed: f64, err: &mut dyn Write) -> io::Result<()> {
    let Some(stats) = &session.stats else {
        writeln!(err, "nothing decoded")?;
        return Ok(());
    };
    let seconds = stats.samples as f64 / f64::from(session.sampling_frequency.max(1));
    writeln!(
        err,
        "decoded {} access units, {} samples x {} channels ({}), {} dropped duplicates",
        stats.units,
        stats.samples,
        session.channels,
        format_duration(seconds),
        session.duplicates_dropped
    )?;
    writeln!(
        err,
        "lossless checks: {} performed, {} failed{}; max_bits violations: {}; segment problems: {}",
        stats.lossless_checks,
        stats.lossless_mismatches,
        match stats.lossless_checks_skipped {
            0 => String::new(),
            n => format!(", {n} skipped"),
        },
        stats.max_bits_violations,
        stats.segment_problems
    )?;
    if session.clipped > 0 {
        writeln!(err, "{} samples clipped to 24 bits", session.clipped)?;
    }
    print_concealment(&session.concealment, session.sampling_frequency, err)?;
    if let Some(p) = &stats.first_problem {
        writeln!(err, "first problem: {p}")?;
    }
    writeln!(err, "channels: {}", session.labels.join(" "))?;
    writeln!(
        err,
        "speed: {elapsed:.2} s ({:.0}x realtime)",
        seconds / elapsed.max(1e-9)
    )?;
    Ok(())
}

/// Options of the decode command.
#[derive(Debug, Clone)]
pub struct Options {
    /// The presentation asked for; `None` for the default (see
    /// `default_presentation`).
    pub presentation: Option<usize>,
    pub format: Format,
    pub order: Order,
    pub keep_duplicates: bool,
    /// Begin the output this many seconds into the stream (TrueHD only).
    pub start: Option<f64>,
    /// What to do with an access unit that cannot be read.
    pub on_error: OnError,
    /// What to do with a burst after access units that are missing.
    pub on_burst: OnBurst,
    /// Fill what the clock alone shows is missing
    /// ([`Session::fill_missing`]).
    pub fill_missing: bool,
    /// The sample format written (`--sample-format`); `None` for the 24-bit
    /// integers the decode makes.
    pub sample_format: Option<WavSample>,
    /// A mono file of each channel (`--split-mono`).
    pub split_mono: bool,
    /// A `bext` chunk in a WAVE file (`--bext`), its time reference the
    /// first sample written ([`bext_chunk`]).
    pub bext: bool,
    /// The threads the decode runs on, the calling one among them
    /// ([`crate::threads`]): 1, or 0, for that one alone. What is written and
    /// said does not depend on it.
    pub threads: usize,
}

impl Options {
    /// How the samples are written: in a file of `format`, a headerless one
    /// for an object format (whose decode writes no samples of its own).
    #[must_use]
    pub fn pcm_form(&self) -> crate::output::PcmForm {
        crate::output::PcmForm {
            container: self
                .format
                .container()
                .unwrap_or(crate::output::Container::Pcm),
            sample: self.sample_format,
            split: self.split_mono,
            bext: self.bext,
        }
    }
}

/// Bytes of the WAVE header `decode` writes for a file of integers without
/// `bext`: `RIFF`/`WAVE`, the `JUNK` chunk that becomes `ds64` past 4 GiB, a
/// 40-byte extensible `fmt `, and the `data` chunk header. A file of floats
/// has a `fact` chunk before `data`, [`WAV_FACT_LEN`] more, and `--bext` a
/// `bext` chunk before `fmt `, 8 + [`BEXT_LEN`] more.
pub const WAV_HEADER_LEN: u64 = 12 + 8 + oadec_spatial::DS64_LEN as u64 + 8 + 40 + 8;

/// Byte offset of the 32-bit size of the `data` chunk, in a file of
/// integers without `bext` ([`WAV_HEADER_LEN`]). In every file it is the
/// four bytes before the samples, which `fact` and `bext` push further on;
/// in a file of floats the bytes here are the size of `fact`.
pub const WAV_DATA_SIZE_POS: u64 = WAV_HEADER_LEN - 4;

/// Bytes of the `fact` chunk of a WAVE file of floats, between `fmt ` and
/// `data`: its header and the samples of each channel as 32 bits. A file of
/// integers has none, and its header is [`WAV_HEADER_LEN`] long.
pub const WAV_FACT_LEN: u64 = 12;

/// The `fact` chunk of a WAVE file of floats: `dwSampleLength`, the samples
/// of each channel, is `frames`, or `0xFFFFFFFF` where that is past 32 bits
/// or not known.
#[must_use]
pub fn wave_fact_chunk(frames: u64) -> [u8; WAV_FACT_LEN as usize] {
    let count = u32::try_from(frames).unwrap_or(u32::MAX);
    let mut out = [0; WAV_FACT_LEN as usize];
    out[..4].copy_from_slice(b"fact");
    out[4..8].copy_from_slice(&4u32.to_le_bytes());
    out[8..].copy_from_slice(&count.to_le_bytes());
    out
}

/// Sample format of an output: what a decode makes, and what
/// `--sample-format` asks to be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavSample {
    /// 24-bit integer PCM (TrueHD).
    Int24,
    /// 32-bit IEEE float (E-AC-3, a render).
    Float32,
    /// 32-bit integer PCM, which no decode makes: only written
    /// (`--sample-format s32`).
    Int32,
}

impl WavSample {
    /// Bytes of one sample.
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Self::Int24 => 3,
            Self::Float32 | Self::Int32 => 4,
        }
    }

    /// Whether the samples are IEEE floats.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::Float32)
    }
}

/// What the `fmt ` chunk of a WAVE output says.
#[derive(Debug, Clone, Copy)]
pub struct WavSpec {
    pub channels: u16,
    pub rate: u32,
    /// `dwChannelMask`.
    pub mask: u32,
    pub sample: WavSample,
}

impl WavSpec {
    pub(crate) fn block_align(self) -> u16 {
        self.channels * self.sample.bytes() as u16
    }
}

/// The body of the extensible `fmt ` chunk of samples shaped as `spec`:
/// what a WAVE file, a stream of the decode and a Wave64 file all say.
pub(crate) fn wave_fmt_body(spec: WavSpec) -> Vec<u8> {
    let bits = spec.block_align() / spec.channels.max(1) * 8;
    let mut out = Vec::with_capacity(40);
    out.extend_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
    out.extend_from_slice(&spec.channels.to_le_bytes());
    out.extend_from_slice(&spec.rate.to_le_bytes());
    out.extend_from_slice(&(spec.rate * u32::from(spec.block_align())).to_le_bytes());
    out.extend_from_slice(&spec.block_align().to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&22u16.to_le_bytes()); // cbSize
    out.extend_from_slice(&bits.to_le_bytes()); // valid bits
    out.extend_from_slice(&spec.mask.to_le_bytes());
    // KSDATAFORMAT_SUBTYPE_PCM (1) or KSDATAFORMAT_SUBTYPE_IEEE_FLOAT (3)
    let format = if spec.sample.is_float() { 0x03 } else { 0x01 };
    out.extend_from_slice(&[
        format, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B,
        0x71,
    ]);
    out
}

/// The extensible `fmt ` chunk of a WAVE output of samples shaped as
/// `spec`, with its header: what a file and a stream of the decode both say.
pub(crate) fn wave_fmt_chunk(spec: WavSpec) -> Vec<u8> {
    let mut out = Vec::with_capacity(48);
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&wave_fmt_body(spec));
    out
}

/// A WAVE file being written.
///
/// The header goes out first with its sizes unknown, the samples after it,
/// and the sizes are written when the file is closed: by `finish`, or by
/// `Drop` when the writer is dropped first because the decode stopped or
/// failed, so the file on disk always declares the samples it holds. The
/// header used to be patched on success only, which left a failed decode's
/// file declaring no data at all. A file whose sizes outgrow 32 bits becomes
/// RF64 when it is closed ([`oadec_spatial::patch_riff_sizes`]); there used to
/// be a 4 GiB limit instead, found after the bytes past it had been written.
#[derive(Debug)]
pub struct WavOut {
    out: BufWriter<File>,
    spec: WavSpec,
    /// Bytes before the samples: the header, `data`'s size its last four.
    header_len: u64,
    /// Where the count of the `fact` chunk is, in a file of floats.
    fact_at: Option<u64>,
    data_len: u64,
    closed: bool,
}

/// Bytes of the body of the `bext` chunk oadec writes: EBU Tech 3285's
/// fields up to the coding history, which is empty.
pub const BEXT_LEN: u32 = 602;

/// The `bext` chunk of EBU Tech 3285 (Broadcast Wave Format), version 1,
/// with its header: the originator `oadec` and the time reference
/// `time_reference`, the samples since the time of day 0 of the first
/// sample of the file. The other fields are empty: the description, the
/// originator's reference, the date and the time of origination (no clock
/// is read, so a decode writes the same bytes on every run), the UMID (all
/// zero: none), the reserved bytes, and the coding history.
#[must_use]
pub fn bext_chunk(time_reference: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + BEXT_LEN as usize);
    out.extend_from_slice(b"bext");
    out.extend_from_slice(&BEXT_LEN.to_le_bytes());
    let mut body = [0u8; BEXT_LEN as usize];
    // Description[256], then Originator[32]
    body[256..256 + 5].copy_from_slice(b"oadec");
    // OriginatorReference[32], OriginationDate[10], OriginationTime[8]
    // stay empty; TimeReferenceLow and TimeReferenceHigh
    body[338..346].copy_from_slice(&time_reference.to_le_bytes());
    // Version
    body[346..348].copy_from_slice(&1u16.to_le_bytes());
    // UMID[64] and Reserved[190] stay zero; no CodingHistory
    out.extend_from_slice(&body);
    out
}

impl WavOut {
    /// Writes the header to `out`.
    pub fn create(out: BufWriter<File>, spec: WavSpec) -> std::io::Result<Self> {
        Self::create_with(out, spec, None)
    }

    /// Writes the header to `out`, with a `bext` chunk of the time
    /// reference `bext` where there is one ([`bext_chunk`]), after the
    /// `JUNK` chunk that becomes `ds64` and before `fmt `.
    pub fn create_with(
        mut out: BufWriter<File>,
        spec: WavSpec,
        bext: Option<u64>,
    ) -> std::io::Result<Self> {
        let mut header = Vec::with_capacity(WAV_HEADER_LEN as usize + 8 + BEXT_LEN as usize);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(b"WAVE");
        header.extend_from_slice(b"JUNK");
        header.extend_from_slice(&oadec_spatial::DS64_LEN.to_le_bytes());
        header.extend_from_slice(&[0; oadec_spatial::DS64_LEN as usize]);
        if let Some(time_reference) = bext {
            header.extend_from_slice(&bext_chunk(time_reference));
        }
        header.extend_from_slice(&wave_fmt_chunk(spec));
        let mut fact_at = None;
        if spec.sample.is_float() {
            fact_at = Some(header.len() as u64 + 8);
            header.extend_from_slice(&wave_fact_chunk(0));
        }
        header.extend_from_slice(b"data");
        header.extend_from_slice(&0u32.to_le_bytes());
        out.write_all(&header)?;
        Ok(Self {
            out,
            spec,
            header_len: header.len() as u64,
            fact_at,
            data_len: 0,
            closed: false,
        })
    }

    /// Appends sample bytes.
    pub fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.out.write_all(bytes)?;
        self.data_len += bytes.len() as u64;
        Ok(())
    }

    /// Writes the sizes and closes the file; returns whether it became RF64.
    pub fn finish(mut self) -> std::io::Result<bool> {
        self.close()
    }

    fn close(&mut self) -> std::io::Result<bool> {
        self.closed = true;
        let pad = self.data_len % 2;
        if pad == 1 {
            self.out.write_all(&[0])?; // the RIFF pad byte, outside the data size
        }
        self.out.flush()?;
        let frames = self.data_len / u64::from(self.spec.block_align().max(1));
        let total = self.header_len + self.data_len + pad;
        let file = self.out.get_mut();
        let long_form = oadec_spatial::patch_riff_sizes(
            file,
            total,
            self.header_len - 4,
            self.data_len,
            frames,
        )?;
        if let Some(at) = self.fact_at {
            use std::io::Seek as _;
            // RF64 keeps the count in `ds64`, and `fact`'s says to look there
            let count = if long_form { u64::MAX } else { frames };
            file.seek(std::io::SeekFrom::Start(at))?;
            file.write_all(&wave_fact_chunk(count)[8..])?;
        }
        file.flush()?;
        Ok(long_form)
    }
}

impl Drop for WavOut {
    fn drop(&mut self) {
        if !self.closed {
            // nothing to report an error to; the decode is already failing
            let _ = self.close();
        }
    }
}

/// Where a decode stopped: an access unit whose major sync changed what the
/// decoder was set up for, or whose restart header or major sync changed the
/// channels of the presentation under it (`oadec_truehd::Error::ConfigChanged`).
///
/// Everything before that unit decoded soundly, so a delivery that has
/// started its output ends it there, finishes the file and exits 7 --
/// `verify` counts the same change and exits 7 on it. The change used to stop
/// the decode with exit 2 before the header was written. A change before any
/// output is still an error: there is nothing to deliver.
#[derive(Debug, Clone, Copy)]
pub struct ConfigStop {
    /// Index of the refused access unit.
    pub unit: u64,
    /// Its byte offset in the file.
    pub offset: u64,
    /// What changed, as a phrase ("the sampling frequency").
    pub what: &'static str,
}

impl ConfigStop {
    /// The stop `err` describes, if it is a configuration change.
    pub fn from_error(err: &anyhow::Error, unit: u64, offset: u64) -> Option<Self> {
        match err.downcast_ref::<oadec_truehd::Error>() {
            Some(&oadec_truehd::Error::ConfigChanged { what }) => Some(Self { unit, offset, what }),
            _ => None,
        }
    }

    /// Says where the output ends.
    pub fn print(&self, samples: u64, err: &mut dyn Write) -> io::Result<()> {
        writeln!(
            err,
            "stopped at access unit {} (byte {}): {} changed at {}; {samples} samples written",
            self.unit,
            self.offset,
            self.what,
            if self.what == oadec_truehd::ConfigChange::CHANNEL_COUNT {
                "a restart header"
            } else {
                "a major sync"
            }
        )?;
        Ok(())
    }

    /// Notes the change in a verdict.
    pub fn note(&self, f: &mut Findings) {
        f.note(
            1,
            &format!(
                "mid-stream configuration change ({}); the output ends there",
                self.what
            ),
        );
    }
}

/// What the samples of a decode are written to.
///
/// A decode calls `begin` once, when its first frame says what the samples
/// are, then `write` for every frame, and `finish` when every sample is in. A
/// stream that held nothing to decode gets `nothing` and none of the others.
pub trait PcmSink {
    /// Whether the output states which channel each of its channels is, as a
    /// WAVE file does and headerless samples do not.
    fn states_the_channels(&self) -> bool;

    /// Whether the output is a file of each channel (`--split-mono`), each
    /// with its channel's own speaker bit: what is warned of is then the
    /// channels whose files have none, and not the mask of the whole.
    fn splits(&self) -> bool {
        false
    }

    /// The names of the channels in the order they are written, the labels
    /// the summary prints, and the WAVE speaker bit of each as a mask, zero
    /// where WAVE has none; said before `begin`, and again before a `begin`
    /// after a change of layout. A sink that writes a file of each channel
    /// names the files by them and gives each its bit; the others have no
    /// use for them.
    fn channel_names(&mut self, names: &[String], masks: &[u32]) {
        let _ = (names, masks);
    }

    /// The first frame is here, and `spec` says what the samples are.
    ///
    /// # Errors
    /// What writing gives.
    fn begin(&mut self, spec: WavSpec) -> std::io::Result<()>;

    /// Samples of every channel in turn, in the format `begin` was given.
    ///
    /// # Errors
    /// What writing gives.
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()>;

    /// A frame decoded to samples, and all of them were left out as was asked
    /// ([`crate::api::PcmOptions::drop_decoder_delay`]). An output that holds
    /// none for that is not one the decode never came to: cut short, it is
    /// partial, and is kept. The others have no use for it.
    fn left_out(&mut self) {}

    /// Every sample is in.
    ///
    /// # Errors
    /// What writing gives.
    fn finish(&mut self) -> std::io::Result<()>;

    /// The stream held nothing to decode: there is no output to keep.
    fn nothing(&mut self);

    /// What was written is not all there was to write: the output ends
    /// before the stream does, and `why`. Said before `finish`; a file is
    /// then kept as partial, and the others have no use for it.
    fn ends_early(&mut self, why: crate::output::Cut) {
        let _ = why;
    }

    /// The first sample of the output is the sample `sample` of the stream,
    /// counted from its first: where `--start` began the decode. Said
    /// before `begin`, where it is not 0; a file that keeps a time
    /// reference (`bext`) keeps it, the others have no use for it.
    fn first_sample(&mut self, sample: u64) {
        let _ = sample;
    }
}

/// A file of samples, or a file of each channel: headerless, WAVE, CAF or
/// Wave64, of the sample format asked for ([`crate::output`]).
pub use crate::output::PcmFile;

/// Samples kept in memory, as the bytes a headerless file would hold.
#[derive(Debug, Default)]
pub struct PcmBytes {
    /// What the samples are, once the first frame has said.
    pub spec: Option<WavSpec>,
    /// The samples.
    pub bytes: Vec<u8>,
}

impl PcmSink for PcmBytes {
    fn states_the_channels(&self) -> bool {
        false
    }

    fn begin(&mut self, spec: WavSpec) -> std::io::Result<()> {
        self.spec = Some(spec);
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn nothing(&mut self) {
        self.spec = None;
        self.bytes.clear();
    }
}

/// Appends `pcm` to `buf` as interleaved 24-bit little-endian samples in
/// output order (`order[k]` is the channel written at position `k`); returns
/// how many samples were outside the 24-bit range and were written saturated.
///
/// The bytes are sized once and filled in place, three at a time, instead of
/// growing the buffer by three bytes a sample.
fn pack_24le(pcm: &[[i32; 16]], order: &[usize], buf: &mut Vec<u8>) -> u64 {
    if order.is_empty() {
        return 0;
    }
    let start = buf.len();
    buf.resize(start + pcm.len() * order.len() * 3, 0);
    let mut clipped = 0;
    for (out, row) in buf[start..].chunks_exact_mut(order.len() * 3).zip(pcm) {
        for (bytes, &ch) in out.as_chunks_mut::<3>().0.iter_mut().zip(order) {
            let (v, saturated) = oadec_spatial::clamp_i24(row[ch]);
            clipped += u64::from(saturated);
            let [low, middle, high, _] = v.to_le_bytes();
            *bytes = [low, middle, high];
        }
    }
    clipped
}

/// The presentation a decode takes when none is named: the 8-channel one
/// of a TrueHD stream, as it always has been, and the widest one a DVD-Audio
/// (FBB) stream carries, which has no 8-channel presentation.
fn default_presentation(source: &Source) -> usize {
    let mut head = Vec::new();
    if let Ok(f) = source.open() {
        use std::io::Read as _;
        let _ = f.take(1 << 20).read_to_end(&mut head);
    }
    let mut extractor = oadec_truehd::Extractor::new();
    extractor.push(&head);
    let first = extractor.next_unit().ok().flatten().or_else(|| {
        extractor
            .finish()
            .ok()
            .and_then(|(units, _)| units.into_iter().next())
    });
    default_presentation_of(first.as_ref())
}

/// [`default_presentation`] of a stream whose first access unit is `first`.
pub(crate) fn default_presentation_of(first: Option<&Unit>) -> usize {
    first
        .and_then(|unit| AccessUnit::parse(&unit.bytes, None).ok())
        .and_then(|(au, _)| au.major_sync)
        .filter(oadec_truehd::MajorSync::is_fbb)
        .and_then(|ms| ms.presentation_map().max_carried())
        .unwrap_or(2)
}

/// What a decode of a TrueHD presentation did, with the checks of `verify`
/// that ran beside it still to be heard.
#[derive(Debug)]
pub struct Decoded {
    summary: Summary,
    stopped: Option<ConfigStop>,
    samples: u64,
    elapsed: f64,
    pass: input::PassSummary,
    check: crate::verify::StreamChecking,
    /// The track of a Matroska file the stream was read from.
    pub(crate) track: Option<crate::source::MkvTrack>,
}

impl Decoded {
    /// Says on stderr what was decoded, and where the output ends if it ends
    /// early.
    pub fn print_summary(&self, err: &mut dyn Write) -> io::Result<()> {
        if let Some(stop) = &self.stopped {
            stop.print(self.samples, err)?;
        }
        print_summary(&self.summary, self.elapsed, err)?;
        Ok(())
    }

    /// Waits for the checks of `verify` and gives everything that was found
    /// wrong, by them and by the decode.
    ///
    /// # Errors
    /// When the checks could not read the stream.
    pub fn findings(self) -> Result<Findings> {
        self.findings_for(None)
    }

    fn findings_for(self, delivery: Option<(&Source, &mut dyn Write)>) -> Result<Findings> {
        let check = crate::verify::join_delivery_check(self.check)?;
        if let Some((source, err)) = delivery {
            check.say(source, None);
            print_timing_warnings(check.timing_warnings, err)?;
        }
        let stream = check.verdict;
        let mut f = truehd_findings(&self.pass, self.summary.stats.as_ref(), &stream);
        f.note(self.summary.clipped, "samples clipped to 24 bits");
        note_concealment(&self.summary.concealment, &mut f);
        if let Some(stop) = &self.stopped {
            stop.note(&mut f);
        }
        Ok(f)
    }
}

/// What a decode of a TrueHD presentation does with each access unit,
/// whichever pass hands the units over: [`decode`] from a source, or a
/// stream decoded as it arrives.
#[derive(Debug)]
pub(crate) struct Delivery {
    pub(crate) session: Session,
    output_started: bool,
    /// Samples written, per channel.
    pub(crate) samples: u64,
    /// Where the output ended at a change of configuration.
    pub(crate) stopped: Option<ConfigStop>,
    buf: Vec<u8>,
    /// That the presentation is gone was told, and nothing has come since.
    gone_told: bool,
}

/// What an access unit came to in a [`Delivery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taken {
    /// Nothing was written: the unit came before the start, was a duplicate
    /// dropped, or came after the output ended.
    Nothing,
    /// Its samples were written.
    Written,
    /// The configuration changed at it and the output ends before it.
    Stopped,
    /// The configuration changed at it, the change was followed, and its
    /// samples, shaped by the new configuration, were written after the
    /// sink was begun again with that shape.
    Changed,
    /// The configuration changed at it and the presentation is not in the
    /// new one: nothing of it is written until a change brings it back. Told
    /// once, at the first unit it is gone at.
    Gone,
}

impl Delivery {
    /// A delivery of `presentation` as `opts` ask.
    ///
    /// # Errors
    /// A start before the beginning of the stream.
    pub(crate) fn new(opts: &Options, presentation: usize) -> Result<Self> {
        let mut session = Session::new(presentation, opts.keep_duplicates, opts.order);
        session.on_error(opts.on_error);
        session.on_burst(opts.on_burst);
        session.fill_missing(opts.fill_missing);
        if let Some(seconds) = opts.start {
            if seconds < 0.0 {
                bail!("--start takes a time in seconds, not {seconds}");
            }
            session.start_at(seconds);
        }
        Ok(Self {
            session,
            output_started: false,
            samples: 0,
            stopped: None,
            buf: Vec::with_capacity(160 * 16 * 3),
            gone_told: false,
        })
    }

    /// Decodes `unit`, whose sound is vouched for or not ([`Lookout`]), and
    /// writes its samples to `sink`; what the decode has to say goes to
    /// `remarks`.
    ///
    /// # Errors
    /// What the decode gives where it cannot go on, and what the sink gives.
    pub(crate) fn take(
        &mut self,
        unit: &Unit,
        sound: bool,
        sink: &mut dyn PcmSink,
        remarks: &mut dyn Write,
    ) -> Result<Taken> {
        if self.stopped.is_some() {
            // the rest is still framed, so the verdict covers the whole file
            return Ok(Taken::Nothing);
        }
        let session = &mut self.session;
        session.shaper.sound = sound;
        let index = session.stats().map_or(0, |s| s.units);
        let frame = match session.decode(unit, remarks) {
            Ok(frame) => frame,
            Err(e) => {
                return match ConfigStop::from_error(&e, index, unit.offset) {
                    Some(stop) if self.output_started => {
                        self.stopped = Some(stop);
                        Ok(Taken::Stopped)
                    }
                    _ => Err(e),
                };
            }
        };
        let Some(frame) = frame else {
            if self.session.gone && !self.gone_told {
                self.gone_told = true;
                return Ok(Taken::Gone);
            }
            return Ok(Taken::Nothing);
        };
        let first = !self.output_started;
        let changed = frame.changed;
        let spec = WavSpec {
            channels: frame.channels as u16,
            rate: frame.sampling_frequency,
            mask: frame.channel_mask,
            sample: WavSample::Int24,
        };
        let warning = (first && sink.states_the_channels())
            .then(|| frame.mask_warning_of(sink.splits()))
            .flatten();
        let named = (first || changed).then(|| (frame.names(), frame.masks()));
        let buf = &mut self.buf;
        buf.clear();
        buf.resize(frame.lead_silence * frame.order.len() * 3, 0);
        let clipped = pack_24le(frame.pcm, frame.order, buf);
        self.samples += (frame.lead_silence + frame.pcm.len()) as u64;
        if first {
            self.output_started = true;
            if let Some(warning) = warning {
                writeln!(remarks, "warning: {warning}")?;
            }
            if let Some(sample) = session.started_at_sample {
                sink.first_sample(sample);
            }
        }
        if let Some((names, masks)) = named {
            sink.channel_names(&names, &masks);
            sink.begin(spec)?;
        }
        self.gone_told = false;
        session.shaper.clipped += clipped;
        sink.write(buf)?;
        Ok(if changed {
            Taken::Changed
        } else {
            Taken::Written
        })
    }
}

/// Runs the command.
pub fn run(source: &Source, output: &Path, opts: &Options, err: &mut dyn Write) -> Result<bool> {
    let input = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    let mut file = PcmFile::deferred(output, opts.pcm_form(), input);
    // what the file could not take back goes with the error
    let decoded = decode(source, opts, &mut file, err).map_err(|e| carrying(e, file.given_up()))?;
    decoded.print_summary(err)?;
    for line in file.said() {
        writeln!(err, "{line}")?;
    }
    if let Some(watcher) = source.diagnostic_watcher() {
        diagnose_clipping(watcher, file.clipping(), decoded.summary.clipped, None);
        if let Some(stop) = &decoded.stopped {
            watcher.diagnostic(
                "layout_change",
                oadec_diag::Severity::Warning,
                stop.what,
                None,
            );
        }
    }
    let findings = decoded.findings_for(Some((source, err)))?;
    source.record().found(None, &findings);
    Ok(findings.report_clean(err)?)
}

pub(crate) fn diagnose_clipping(
    watcher: &dyn crate::source::Watcher,
    conversion: Option<crate::output::Clipping>,
    clipped: u64,
    member: Option<u8>,
) {
    let count = clipped + conversion.map_or(0, |c| c.samples);
    if count > 0 {
        let severity = if clipped > 0 {
            oadec_diag::Severity::Error
        } else {
            oadec_diag::Severity::Warning
        };
        watcher.diagnostic(
            "clipping",
            severity,
            &format!("{count} samples clipped"),
            member,
        );
    }
}

/// Decodes a presentation of a TrueHD stream into `sink` and prints nothing.
/// What a decode has to say while it runs, a line at a time, goes to
/// `remarks`.
pub fn decode(
    source: &Source,
    opts: &Options,
    sink: &mut dyn PcmSink,
    remarks: &mut dyn Write,
) -> Result<Decoded> {
    let started = Instant::now();
    // the checks of `verify` read the stream in a pass of their own, beside the
    // decode: a presentation reads only its substreams, and only some outputs
    // parse the object metadata
    let check = crate::verify::spawn_stream_check(source);
    let presentation = opts
        .presentation
        .unwrap_or_else(|| default_presentation(source));
    let mut delivery = Delivery::new(opts, presentation)?;
    let sections = Sections::new(opts.threads, presentation);
    if let Some(sections) = &sections {
        delivery.session.take_from(sections.ahead());
    }
    let mut lookout = Lookout::default();
    let mut take = |delivery: &mut Delivery, unit: &Unit, sound: bool| {
        delivery.take(unit, sound, sink, remarks).map(|_| ())
    };
    let pass = threads::walk(
        sections,
        |unit| {
            let session = &delivery.session;
            let ear = || Ear::of(vec![session.copy()]);
            match lookout.hear(unit, session.is_late(unit), ear) {
                None => take(&mut delivery, unit, false),
                Some(ready) => ready
                    .iter()
                    .try_for_each(|(unit, sound)| take(&mut delivery, unit, *sound != 0)),
            }
        },
        |each| input::for_each_unit(source, |unit| each(Cow::Owned(unit))),
    );
    for (unit, sound) in lookout.end() {
        take(&mut delivery, &unit, sound != 0)?;
    }
    let pass = pass?;
    let Delivery {
        session,
        samples,
        stopped,
        ..
    } = delivery;
    if session.stats().is_none() {
        // Nothing framed as TrueHD: there is no output to deliver and nothing
        // to judge, which is an unusable input (exit 2), not a clean run.
        sink.nothing();
        // ... unless the file was fine and the start was simply never reached,
        // which is a different complaint and names a different fix.
        if let Some(complaint) = session.start_never_reached() {
            bail!("{complaint}");
        }
        return Err(crate::info::no_stream(source));
    }
    if stopped.is_some() {
        sink.ends_early(crate::output::Cut::Layout);
    }
    sink.finish()?;
    Ok(Decoded {
        summary: session.summary(),
        stopped,
        samples,
        elapsed: started.elapsed().as_secs_f64(),
        pass,
        check,
        track: source.track().cloned(),
    })
}

/// The file presentation `p` of a decode of every presentation to `name` is
/// written to: the presentation's number after a `p`, before the extension or
/// after a name that has none: `out.wav` gives `out.p0.wav`, `out.p1.wav`;
/// `out` gives `out.p0`.
#[must_use]
pub fn presentation_file(name: &Path, p: usize) -> PathBuf {
    member_file(name, 'p', p)
}

/// The file programme `id` of a decode of every programme to `name` is
/// written to, by the rule of [`presentation_file`] with a `g` (the
/// programme is the group of an independent substream and the dependent
/// substreams after it): `out.wav` gives `out.g0.wav`, `out.g2.wav`; `out`
/// gives `out.g0`.
#[must_use]
pub fn programme_file(name: &Path, id: u8) -> PathBuf {
    member_file(name, 'g', usize::from(id))
}

/// `name` with `.{letter}{n}` before its extension, or after it where it has
/// none.
fn member_file(name: &Path, letter: char, n: usize) -> PathBuf {
    match (name.file_stem(), name.extension()) {
        (Some(stem), Some(ext)) => {
            let mut file = stem.to_os_string();
            file.push(format!(".{letter}{n}."));
            file.push(ext);
            name.with_file_name(file)
        }
        _ => {
            let mut file = name.as_os_str().to_os_string();
            file.push(format!(".{letter}{n}"));
            PathBuf::from(file)
        }
    }
}

/// One presentation of [`run_every`]: what is made of it and where.
#[derive(Debug)]
struct Written {
    presentation: usize,
    path: PathBuf,
    shaper: Shaper,
    file: PcmFile,
    started: bool,
    samples: u64,
    stopped: Option<ConfigStop>,
}

/// The decoder of every presentation, with the samples of a unit, and what
/// is made of each.
type Every = (Option<(oadec_truehd::MultiDecoder, u32)>, Vec<Written>);

/// A write that fails ends the run, and takes back the files of every
/// presentation with its own (docs/output.md): where one of `files` failed
/// to write, every one of them is taken back. A pass that fails on its
/// stream keeps them. Says whether it took them back, with a line for each
/// file it could not remove: those of the file that failed first, which
/// took itself back as it failed, then the others in order.
fn take_back_if_one_failed(files: &mut [&mut PcmFile]) -> Option<Vec<String>> {
    let failed = files.iter().any(|f| f.failed());
    if !failed {
        return None;
    }
    let mut lines: Vec<String> = files
        .iter_mut()
        .filter(|f| f.failed())
        .flat_map(|f| f.given_up())
        .collect();
    for file in files {
        PcmSink::nothing(*file);
        lines.extend(file.given_up());
    }
    Some(lines)
}

/// The pass over the stream failed. Where a write failed, every file is
/// taken back; where the stream failed, each file that holds samples is
/// kept as partial, but for one that cannot be closed. Returns a line for
/// each file that could not be removed, in the order the run tried
/// ([`take_back_if_one_failed`]), or for each kept.
fn end_failed_pass(files: &mut [&mut PcmFile]) -> Vec<String> {
    let mut lines = take_back_if_one_failed(files).unwrap_or_default();
    // the files kept, and those a file that could not be made took back
    lines.extend(files.iter_mut().flat_map(|f| f.given_up()));
    lines
}

/// `decode -p all`: every presentation the stream carries, decoded in one
/// pass ([`oadec_truehd::MultiDecoder`]), each to a file of its own named by
/// [`presentation_file`]. A presentation that is a copy of another is not
/// written: it is that one. Each file holds what `decode -p N` of its
/// presentation writes, byte for byte: the decoder of each is what a decoder
/// of its own would be, and what is made of each unit is made by the same
/// [`Shaper`]. Units that cannot be read are concealed, as `decode` does by
/// default. Each file is of the form `form` (a split output: a file of each
/// channel of each presentation). Says on `err` what each presentation came
/// to, and returns the worst verdict of them.
///
/// # Errors
/// When the stream cannot be read or holds no stream, when a file cannot be
/// written, and when a decode cannot go on.
#[expect(
    clippy::too_many_arguments,
    reason = "each is an option of the command line"
)]
pub fn run_every(
    source: &Source,
    output: &Path,
    form: crate::output::PcmForm,
    order: Order,
    keep_duplicates: bool,
    on_burst: OnBurst,
    fill_missing: bool,
    err: &mut dyn Write,
) -> Result<Verdict> {
    let started = Instant::now();
    let input_guard = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    // the checks of `verify`, beside the decode, as every TrueHD delivery runs
    // them
    let check = crate::verify::spawn_stream_check(source);
    let wav = form.container.states_the_channels();
    let mut of: Every = (None, Vec::new());
    let mut buf = Vec::with_capacity(160 * 16 * 3);
    let member_failed = |presentation, error: &(dyn std::error::Error + 'static)| {
        if let Some(watcher) = source.diagnostic_watcher() {
            watcher.member_failed(
                u8::try_from(presentation).expect("presentation index fits"),
                error,
            );
        }
    };
    let mut on_unit = |(decoder, every): &mut Every, unit: &Unit, sound: u8| {
        if decoder.is_none() {
            let (au, _) = AccessUnit::parse(&unit.bytes, None)?;
            let Some(ms) = au.major_sync else {
                bail!("the stream does not start with a major sync");
            };
            let config = oadec_truehd::StreamConfig::from_major_sync(&ms)?;
            let carried: Vec<usize> = (0..oadec_truehd::MAX_PRESENTATIONS)
                .filter(|&p| config.presentations.is_carried(p))
                .collect();
            let mut made = oadec_truehd::MultiDecoder::new(&ms, &carried)?;
            made.keep_duplicates(keep_duplicates);
            for &p in &carried {
                let path = presentation_file(output, p);
                if !form.split {
                    input_guard
                        .check(&path)
                        .inspect_err(|error| member_failed(p, error))?;
                }
                let mut shaper = Shaper::new(order, OnError::Conceal);
                shaper.on_burst(on_burst);
                shaper.fill_missing(fill_missing);
                shaper.labels = ChannelLabel::presentation(&ms, source_of(&config, p));
                shaper.sampling_frequency = config.sampling_frequency;
                let mut file = PcmFile::deferred(&path, form, input_guard.clone());
                if output.extension().is_none() {
                    file.ends_in_a_label();
                }
                if let Ok(id) = u8::try_from(p) {
                    file.of_member(id);
                    source.record().member(id);
                }
                every.push(Written {
                    presentation: p,
                    file,
                    path,
                    shaper,
                    started: false,
                    samples: 0,
                    stopped: None,
                });
            }
            *decoder = Some((made, u32::from(config.samples_per_au)));
        }
        let Some((multi, samples_per_unit)) = decoder.as_mut() else {
            return Ok(());
        };
        if every.iter().all(|w| w.stopped.is_some()) {
            // the rest is still framed, so the verdict covers the whole file
            return Ok(());
        }
        let indices: Vec<u64> = every
            .iter()
            .map(|w| multi.stats(w.presentation).map_or(0, |s| s.units))
            .collect();
        for (k, w) in every.iter_mut().enumerate() {
            w.shaper.sound = sound & 1 << k != 0;
        }
        let decoded = match multi.decode_concealing(&unit.bytes) {
            Ok(decoded) => decoded,
            Err(e) => {
                let e = anyhow::Error::new(e)
                    .context(format!("decoding access unit at byte {}", unit.offset));
                for (w, &index) in every.iter_mut().zip(&indices) {
                    if w.stopped.is_some() {
                        continue;
                    }
                    match ConfigStop::from_error(&e, index, unit.offset) {
                        Some(stop) if w.started => w.stopped = Some(stop),
                        _ => return Err(e),
                    }
                }
                return Ok(());
            }
        };
        for (w, &index) in every.iter_mut().zip(&indices) {
            if w.stopped.is_some() {
                continue;
            }
            if let Some(e) = decoded.stopped(w.presentation) {
                // a change of this presentation's channels stops it alone,
                // where `decode -p N` stops (round 8, K10)
                let what = match e {
                    &oadec_truehd::Error::ConfigChanged { what } => what,
                    other => bail!("decoding access unit at byte {}: {other}", unit.offset),
                };
                if !w.started {
                    return Err(
                        anyhow::Error::new(oadec_truehd::Error::ConfigChanged { what })
                            .context(format!("decoding access unit at byte {}", unit.offset)),
                    );
                }
                w.stopped = Some(ConfigStop {
                    unit: index,
                    offset: unit.offset,
                    what,
                });
                continue;
            }
            let Some(oadec_truehd::PresentationOut::Available { decoded, fault }) =
                decoded.presentation(w.presentation)
            else {
                continue;
            };
            let Some(frame) = w.shaper.shape(
                unit,
                index,
                *samples_per_unit,
                decoded,
                fault.map(|e| e as &dyn std::fmt::Display),
                false,
            ) else {
                continue;
            };
            if !w.started {
                w.started = true;
                if wav && let Some(warning) = frame.mask_warning_of(form.split) {
                    writeln!(err, "warning: presentation {}: {warning}", w.presentation)?;
                }
                PcmSink::channel_names(&mut w.file, &frame.names(), &frame.masks());
                PcmSink::begin(
                    &mut w.file,
                    WavSpec {
                        channels: frame.channels as u16,
                        rate: frame.sampling_frequency,
                        mask: frame.channel_mask,
                        sample: WavSample::Int24,
                    },
                )
                .inspect_err(|error| member_failed(w.presentation, error))?;
            }
            buf.clear();
            buf.resize(frame.lead_silence * frame.order.len() * 3, 0);
            let clipped = pack_24le(frame.pcm, frame.order, &mut buf);
            w.samples += (frame.lead_silence + frame.pcm.len()) as u64;
            PcmSink::write(&mut w.file, &buf)
                .inspect_err(|error| member_failed(w.presentation, error))?;
            w.shaper.clipped += clipped;
        }
        Ok(())
    };
    let mut lookout = Lookout::default();
    let mut pass = input::for_each_unit(source, |unit| {
        let (decoder, every) = &of;
        let decoder = decoder.as_ref().map(|(multi, _)| multi);
        let goes_on = every.iter().any(|w| w.stopped.is_none());
        let late = goes_on && decoder.is_some_and(|multi| multi.would_be_late(&unit.bytes));
        let ear = || {
            let presentations = every.iter().map(|w| w.presentation).collect();
            Ear::of_every(decoder.expect("one is late").clone(), presentations)
        };
        match lookout.hear(&unit, late, ear) {
            None => on_unit(&mut of, &unit, 0),
            Some(ready) => ready
                .iter()
                .try_for_each(|(unit, sound)| on_unit(&mut of, unit, *sound)),
        }
    });
    for (unit, sound) in lookout.end() {
        if let Err(e) = on_unit(&mut of, &unit, sound) {
            pass = Err(e);
            break;
        }
    }
    let (decoder, mut every) = of;
    let pass = match pass {
        Ok(pass) => pass,
        Err(e) => {
            let lines =
                end_failed_pass(&mut every.iter_mut().map(|w| &mut w.file).collect::<Vec<_>>());
            return Err(carrying(e, lines));
        }
    };
    // a close is a write, and so is the way to the disk of a file that is to
    // replace another: one that fails takes back every presentation
    for w in &mut every {
        if w.stopped.is_some() {
            w.file.ends_early(crate::output::Cut::Layout);
        }
        if let Err(e) = w.file.ready() {
            member_failed(w.presentation, &e);
            let lines =
                end_failed_pass(&mut every.iter_mut().map(|w| &mut w.file).collect::<Vec<_>>());
            return Err(carrying(e.into(), lines));
        }
    }
    // all are whole: one that cannot have its name does not keep the others
    // from theirs
    let mut held = None;
    for w in &mut every {
        if let Err(e) = PcmSink::finish(&mut w.file) {
            member_failed(w.presentation, &e);
            held.get_or_insert(e);
        }
        for line in w.file.given_up() {
            writeln!(err, "{line}")?;
        }
    }
    let Some((multi, _)) = decoder else {
        return Err(crate::info::no_stream(source));
    };
    let checked = crate::verify::join_delivery_check(check)?;
    print_timing_warnings(checked.timing_warnings, err)?;
    let stream = checked.verdict.clone();
    let elapsed = started.elapsed().as_secs_f64();
    let mut worst = Verdict::Clean;
    for w in every {
        let stats = multi.stats(w.presentation);
        // where its file is; the files of a split output are said below
        let path = match w.file.delivered() {
            [file] if !form.split => &file.path,
            _ => &w.path,
        };
        writeln!(err, "presentation {}: {}", w.presentation, path.display())?;
        if let Some(stop) = &w.stopped {
            stop.print(w.samples, err)?;
        }
        let summary = w.shaper.summary(stats);
        print_summary(&summary, elapsed, err)?;
        for line in w.file.said() {
            writeln!(err, "{line}")?;
        }
        if let Some(watcher) = source.diagnostic_watcher() {
            let member = u8::try_from(w.presentation).ok();
            checked.say(source, member);
            diagnose_clipping(watcher, w.file.clipping(), summary.clipped, member);
            if let Some(stop) = &w.stopped {
                watcher.diagnostic(
                    "layout_change",
                    oadec_diag::Severity::Warning,
                    stop.what,
                    member,
                );
            }
        }
        let mut f = truehd_findings(&pass, stats, &stream);
        f.note(summary.clipped, "samples clipped to 24 bits");
        note_concealment(&summary.concealment, &mut f);
        if let Some(stop) = &w.stopped {
            stop.note(&mut f);
        }
        source.record().found(u8::try_from(w.presentation).ok(), &f);
        let verdict = f.report(err)?;
        worst = match (worst, verdict) {
            (Verdict::Faulty, _) | (_, Verdict::Faulty) => Verdict::Faulty,
            (Verdict::Lossy, _) | (_, Verdict::Lossy) => Verdict::Lossy,
            _ => Verdict::Clean,
        };
    }
    held.map_or(Ok(worst), |e| Err(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gap filled with silence before a repeated unit, which writes no
    /// samples of its own: what fades down after it does so from silence.
    #[test]
    fn a_burst_after_a_filled_gap_fades_down_from_silence() {
        let mut shaper = Shaper::new(Order::Stream, OnError::Conceal);
        shaper.on_burst(OnBurst::Mute);
        shaper.sampling_frequency = 48_000;
        let mut unit = Unit {
            offset: 0,
            bytes: vec![0; 100],
            has_major_sync: false,
            resynced: false,
            gap_before: None,
        };
        let sound = [[1_000; 16]; 40];
        let burst = [[8_000_000; 16]; 40];
        let decoded = oadec_truehd::Decoded {
            pcm: &sound,
            channels: 2,
            duplicate: false,
            concealed: false,
            peaks: None,
            output_delta: Some(0),
            branch: None,
            lost_before: false,
            suspect: false,
        };
        shaper.shape(&unit, 0, 40, decoded, None, false).unwrap();
        unit.gap_before = Some(oadec_truehd::Gap {
            bytes: 100,
            ..oadec_truehd::Gap::default()
        });
        let repeated = oadec_truehd::Decoded {
            duplicate: true,
            output_delta: Some(40),
            ..decoded
        };
        let frame = shaper.shape(&unit, 1, 40, repeated, None, false).unwrap();
        assert_eq!((frame.lead_silence, frame.pcm.len()), (40, 0));
        unit.gap_before = None;
        let lost = oadec_truehd::Decoded {
            pcm: &burst,
            output_delta: None,
            lost_before: true,
            suspect: true,
            ..decoded
        };
        let frame = shaper.shape(&unit, 2, 40, lost, None, false).unwrap();
        assert!(frame.pcm.iter().all(|row| row[..2] == [0; 2]));
    }

    #[cfg(windows)]
    #[test]
    fn r14_p1_another_writer_can_open_the_input_during_decode() {
        use crate::source::{Walk, Watcher};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        #[derive(Debug)]
        struct Probe {
            path: PathBuf,
            opened_for_writing: AtomicBool,
        }

        struct NoProgress;
        impl Walk for NoProgress {
            fn at(&mut self, _: u64) {}
        }

        impl Watcher for Probe {
            fn begin(&self, what: &'static str, _: u64) -> Box<dyn Walk> {
                if what == "reading" {
                    let open = std::fs::File::options().append(true).open(&self.path);
                    self.opened_for_writing
                        .store(open.is_ok(), Ordering::Relaxed);
                }
                Box::new(NoProgress)
            }
        }

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/truehd-20-44k.thd");
        let dir = std::env::temp_dir().join(format!("oadec-shared-input-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("input.thd");
        std::fs::copy(fixture, &path).unwrap();
        let probe = Arc::new(Probe {
            path: path.clone(),
            opened_for_writing: AtomicBool::new(false),
        });
        let source = Source::file(&path).watched(probe.clone());
        let out = dir.join("output.wav");
        let options = Options {
            presentation: None,
            format: Format::Wav,
            order: Order::Interchange,
            keep_duplicates: false,
            start: None,
            on_error: OnError::Conceal,
            on_burst: OnBurst::Mute,
            fill_missing: false,
            sample_format: None,
            split_mono: false,
            bext: false,
            threads: 1,
        };
        assert!(run(&source, &out, &options, &mut Vec::new()).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(probe.opened_for_writing.load(Ordering::Relaxed));
    }

    /// A programme's file is named as a presentation's is, with a `g`.
    #[test]
    fn a_member_is_numbered_before_the_extension_of_the_output() {
        let p = |s: &str, n| presentation_file(Path::new(s), n);
        let g = |s: &str, n| programme_file(Path::new(s), n);
        assert_eq!(p("out.wav", 1), Path::new("out.p1.wav"));
        assert_eq!(g("out.wav", 0), Path::new("out.g0.wav"));
        assert_eq!(g("dir/take.one.pcm", 7), Path::new("dir/take.one.g7.pcm"));
        assert_eq!(g("out", 2), Path::new("out.g2"));
        assert_eq!(p("out", 2), Path::new("out.p2"));
    }

    /// The clock's answer is taken where the bytes the gap skipped put the
    /// loss well inside one wrap and agree with it.
    #[test]
    fn a_gap_is_measured_by_the_clock_where_the_bytes_agree() {
        // 155 units of 40 samples in 400-byte units: bytes and clock agree
        assert_eq!(gap_samples(6200, 155 * 400, 400.0, 40), Some(6200));
        // a few stray bytes between units: nothing was lost
        assert_eq!(gap_samples(0, 100, 400.0, 40), Some(0));
        // the bytes say far less than the clock: a cut they cannot measure
        assert_eq!(gap_samples(5000, 400, 400.0, 40), None);
        // the bytes put the loss past half a wrap of the clock
        assert_eq!(gap_samples(1000, 900 * 400, 400.0, 40), None);
        // nothing decoded yet to take an average from
        assert_eq!(gap_samples(6200, 155 * 400, 0.0, 40), None);
    }

    fn clean_stream() -> crate::verify::StreamCheck {
        crate::verify::StreamCheck {
            clean: true,
            first_problem: None,
        }
    }

    /// A stream `verify` rejects is not a clean delivery, whatever the decode
    /// itself read.
    #[test]
    fn the_verdict_of_verify_makes_a_decode_unclean() {
        let stats = DecodeStats::default();
        assert!(truehd_findings(&empty_pass(), Some(&stats), &clean_stream()).is_clean());
        let rejected = crate::verify::StreamCheck {
            clean: false,
            first_problem: Some("access unit 101: substream 1: parity mismatch".into()),
        };
        assert!(!truehd_findings(&empty_pass(), Some(&stats), &rejected).is_clean());
    }

    fn empty_pass() -> input::PassSummary {
        input::PassSummary {
            stats: oadec_truehd::ExtractStats::default(),
            trailing_bytes: 0,
            final_gap: None,
            file_bytes: 0,
        }
    }

    /// `verify` counts five extra-data faults; the decode verdict used to read
    /// none of them, so a corrupted Evolution frame left `decode` at 0 while
    /// `verify` said 7 about the same file.
    #[test]
    fn every_extra_data_fault_makes_a_decode_unclean() {
        let pass = empty_pass();
        assert!(truehd_findings(&pass, Some(&DecodeStats::default()), &clean_stream()).is_clean());
        type Set = fn(&mut DecodeStats);
        let faults: [(&str, Set); 5] = [
            ("extra_header_parity", |s| s.extra_header_parity = 1),
            ("extra_truncated", |s| s.extra_truncated = 1),
            ("extra_evolution_parity", |s| s.extra_evolution_parity = 1),
            ("extra_padding_nonzero", |s| s.extra_padding_nonzero = 1),
            ("evolution_container_errors", |s| {
                s.evolution_container_errors = 1;
            }),
        ];
        for (name, set) in faults {
            let mut stats = DecodeStats::default();
            set(&mut stats);
            assert!(
                !truehd_findings(&pass, Some(&stats), &clean_stream()).is_clean(),
                "{name} left the decode looking clean"
            );
        }
    }

    use oadec_truehd::ChannelLabel as L;

    const SEVEN_ONE: [L; 8] = [L::L, L::R, L::C, L::LFE, L::Ls, L::Rs, L::Lb, L::Rb];

    /// A mask is written only when it names every output channel, in the
    /// order the samples are written; otherwise the mask is zero, which is the
    /// format's own way of saying the assignment is not stated.
    #[test]
    fn the_wave_mask_names_every_channel_in_bit_order_or_is_zero() {
        // 7.1 in interchange order is L R C LFE Lb Rb Ls Rs: bits 0-5, 9, 10
        let order = L::interchange_order(&SEVEN_ONE, 8);
        assert_eq!(wave_channel_mask(&SEVEN_ONE, &order), (0x63F, None));

        // the same mask over stream order would call Ls Rs the back pair
        let stream: Vec<usize> = (0..8).collect();
        let (mask, warning) = wave_channel_mask(&SEVEN_ONE, &stream);
        assert_eq!(mask, 0);
        assert!(warning.is_some_and(|w| w.contains("order")));

        // 7.1.2 with top side speakers, which WAVE cannot name
        let mut seven_one_two = SEVEN_ONE.to_vec();
        seven_one_two.extend([L::Tsl, L::Tsr]);
        let order = L::interchange_order(&seven_one_two, 10);
        let (mask, warning) = wave_channel_mask(&seven_one_two, &order);
        assert_eq!(mask, 0);
        let warning = warning.unwrap();
        assert!(
            warning.contains("Tsl, Tsr") && warning.contains("unassigned mask"),
            "{warning}"
        );

        // fewer labels than channels: the objects after a one-channel bed
        let order = L::interchange_order(&[L::LFE], 12);
        let (mask, warning) = wave_channel_mask(&[L::LFE], &order);
        assert_eq!(mask, 0);
        assert!(warning.is_some_and(|w| w.contains("obj1, obj2")));

        // and the wide pair, whose old index set bit 31
        let wide = [L::L, L::R, L::Lw, L::Rw];
        let order = L::interchange_order(&wide, 4);
        assert_eq!(wave_channel_mask(&wide, &order).0, 0);
    }

    /// A sample past the 24-bit range saturates, as the CAF and ADM writers
    /// saturate it, instead of losing its top byte -- 1 << 24 used to be
    /// written as zero -- and is counted.
    #[test]
    fn the_24_bit_packer_saturates_and_counts() {
        let mut rows = [[0i32; 16]; 3];
        rows[0][1] = 1 << 24;
        rows[1][1] = -(1 << 24);
        rows[2][0] = -5;
        let mut buf = Vec::new();
        let clipped = pack_24le(&rows, &[1, 0], &mut buf);
        assert_eq!(
            buf,
            [
                0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x00, // 1 << 24, then channel 0
                0x00, 0x00, 0x80, 0x00, 0x00, 0x00, // -(1 << 24)
                0x00, 0x00, 0x00, 0xFB, 0xFF, 0xFF, // -5 is inside the range
            ]
        );
        assert_eq!(clipped, 2);
    }

    /// The packer that sizes its bytes once writes what one that grew them a
    /// sample at a time wrote, after what the buffer already held, for every
    /// order and none.
    #[test]
    fn the_24_bit_packer_appends_as_it_grew() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for trial in 0..500 {
            let rows: Vec<[i32; 16]> = (0..(next() % 9))
                .map(|_| {
                    core::array::from_fn(|_| match next() % 4 {
                        0 => next() as i32,
                        _ => (next() % (1 << 24)) as i32 - (1 << 23),
                    })
                })
                .collect();
            let order: Vec<usize> = (0..(next() % 17)).map(|_| (next() % 16) as usize).collect();
            let head: Vec<u8> = (0..(next() % 7)).map(|_| next() as u8).collect();
            let mut want = head.clone();
            let mut want_clipped = 0;
            for row in &rows {
                for &ch in &order {
                    let (v, saturated) = oadec_spatial::clamp_i24(row[ch]);
                    want_clipped += u64::from(saturated);
                    want.extend_from_slice(&v.to_le_bytes()[..3]);
                }
            }
            let mut buf = head;
            assert_eq!(
                pack_24le(&rows, &order, &mut buf),
                want_clipped,
                "trial {trial}"
            );
            assert_eq!(buf, want, "trial {trial}");
        }
    }

    /// A WAVE output dropped before `finish` -- an error, or a decode that
    /// stopped part way -- still declares the samples it holds. The header
    /// used to be patched on success only, so a decode that failed left
    /// `data` at zero bytes over everything written before the failure.
    #[test]
    fn a_dropped_wav_output_declares_the_bytes_it_wrote() {
        let dir = std::env::temp_dir().join(format!("oadec-wavout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let u32_at = |b: &[u8], at: u64| {
            u64::from(u32::from_le_bytes(
                b[at as usize..at as usize + 4].try_into().unwrap(),
            ))
        };
        let spec = |channels| WavSpec {
            channels,
            rate: 48_000,
            mask: 0,
            sample: WavSample::Int24,
        };

        let path = dir.join("dropped.wav");
        let file = BufWriter::new(File::create(&path).unwrap());
        let mut out = WavOut::create(file, spec(2)).unwrap();
        out.write(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]).unwrap();
        drop(out);
        let b = std::fs::read(&path).unwrap();
        assert_eq!(b.len() as u64, WAV_HEADER_LEN + 12);
        assert_eq!(b[..4], *b"RIFF");
        assert_eq!(u32_at(&b, 4), b.len() as u64 - 8, "RIFF size");
        assert_eq!(b[12..16], *b"JUNK", "room for ds64");
        assert_eq!(
            b[WAV_DATA_SIZE_POS as usize - 4..WAV_DATA_SIZE_POS as usize],
            *b"data"
        );
        assert_eq!(u32_at(&b, WAV_DATA_SIZE_POS), 12, "data size");

        // finished on purpose, with an odd data chunk and so a pad byte
        let path = dir.join("odd.wav");
        let file = BufWriter::new(File::create(&path).unwrap());
        let mut out = WavOut::create(file, spec(1)).unwrap();
        out.write(&[1, 2, 3]).unwrap();
        assert!(!out.finish().unwrap(), "a short file keeps the RIFF form");
        let b = std::fs::read(&path).unwrap();
        assert_eq!(b.len() as u64, WAV_HEADER_LEN + 3 + 1);
        assert_eq!(u32_at(&b, 4), b.len() as u64 - 8, "RIFF size");
        assert_eq!(u32_at(&b, WAV_DATA_SIZE_POS), 3, "data size");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `-p all`: where one presentation's file fails to write, the files
    /// of every presentation go; where none did, all are kept.
    #[test]
    fn r11_p4_one_presentation_that_fails_to_write_takes_back_every_one() {
        let dir = std::env::temp_dir().join(format!("oadec-every-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let spec = WavSpec {
            channels: 1,
            rate: 48_000,
            mask: 0,
            sample: WavSample::Int24,
        };
        for failing in [false, true] {
            let first = dir.join("x.p0.wav");
            let second = if failing {
                dir.join(format!("x.p1.{}.wav", crate::output::FAILS_TO_WRITE))
            } else {
                dir.join("x.p1.wav")
            };
            let form = crate::output::PcmForm::of(crate::output::Container::Wav);
            let mut a = PcmFile::create_as(&first, form).unwrap();
            let mut b = PcmFile::create_as(&second, form).unwrap();
            for f in [&mut a, &mut b] {
                PcmSink::begin(f, spec).unwrap();
                PcmSink::write(f, &[1, 2, 3]).unwrap();
            }
            assert_eq!(PcmSink::finish(&mut b).is_err(), failing);
            assert_eq!(
                take_back_if_one_failed(&mut [&mut a, &mut b]).is_some(),
                failing
            );
            drop((a, b));
            // never finished here, it is kept as partial or taken back
            assert!(!first.exists());
            let partial = dir.join("x.p0.partial.wav");
            assert_eq!(partial.exists(), !failing, "the other presentation");
            assert_eq!(second.exists(), !failing, "the one that failed");
            let _ = std::fs::remove_file(&partial);
            let _ = std::fs::remove_file(&first);
            let _ = std::fs::remove_file(&second);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pass that fails on its stream keeps the file of each presentation
    /// as partial, with what it holds, and says where in their order; one
    /// that cannot be closed goes alone. Where a write failed before, every
    /// one goes. The files that were there stay.
    #[test]
    fn r19_p1_a_pass_that_fails_keeps_each_presentation_as_partial() {
        let dir = std::env::temp_dir().join(format!("oadec-every-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let spec = WavSpec {
            channels: 1,
            rate: 48_000,
            mask: 0,
            sample: WavSample::Int24,
        };
        for (closes, writes) in [(true, true), (false, true), (false, false)] {
            let first = dir.join("x.p0.wav");
            let second = if closes {
                dir.join("x.p1.wav")
            } else {
                dir.join(format!("x.p1.{}.wav", crate::output::FAILS_TO_WRITE))
            };
            for old in [&first, &second] {
                std::fs::write(old, b"old").unwrap();
            }
            let form = crate::output::PcmForm::of(crate::output::Container::Wav);
            let mut a = PcmFile::create_as(&first, form).unwrap();
            let mut b = PcmFile::create_as(&second, form).unwrap();
            for f in [&mut a, &mut b] {
                PcmSink::begin(f, spec).unwrap();
                PcmSink::write(f, &[1, 2, 3]).unwrap();
            }
            if !writes {
                assert!(PcmSink::write(&mut b, &vec![0; 9 << 20]).is_err());
            }
            let lines = end_failed_pass(&mut [&mut a, &mut b]);
            assert_eq!(b.failed(), !closes);
            drop((a, b));
            for old in [&first, &second] {
                assert_eq!(std::fs::read(old).unwrap(), b"old");
                std::fs::remove_file(old).unwrap();
            }
            let mut kept = Vec::new();
            if writes {
                kept.push(dir.join("x.p0.partial.wav"));
            }
            if closes {
                kept.push(dir.join("x.p1.partial.wav"));
            }
            assert_eq!(lines.len(), kept.len(), "{lines:?}");
            for (line, path) in lines.iter().zip(&kept) {
                assert!(line.ends_with(&format!(": {}", path.display())), "{line}");
                // closed, with the sizes of what they hold
                let bytes = std::fs::read(path).unwrap();
                let size_at = WAV_DATA_SIZE_POS as usize;
                assert_eq!(bytes[size_at..size_at + 4], 3u32.to_le_bytes());
                std::fs::remove_file(path).unwrap();
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A decode to a file whose write fails, on one thread and on two, and
    /// `-p all` where a presentation's file cannot be made, leave the files
    /// that were there, even where a program holds them, and have nothing to
    /// say of them.
    #[test]
    fn r19_p1_a_decode_that_cannot_be_written_leaves_the_files_that_were_there() {
        use crate::output::not_taken_back;
        let dir = std::env::temp_dir().join(format!("oadec-run-handed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Source::file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures/truehd-51-88k.thd"),
        );
        let old = |path: &Path| {
            #[cfg(windows)]
            let hold = crate::output::held(path);
            std::fs::write(path, b"old").unwrap();
            #[cfg(not(windows))]
            let hold = std::fs::File::open(path).unwrap();
            hold
        };
        for threads in [1, 2] {
            let out = dir.join(format!("a{threads}.{}.wav", crate::output::FAILS_TO_WRITE));
            let _hold = old(&out);
            let opts = Options {
                presentation: None,
                format: Format::Wav,
                order: Order::Interchange,
                keep_duplicates: false,
                start: None,
                on_error: OnError::Conceal,
                on_burst: OnBurst::Mute,
                fill_missing: false,
                sample_format: None,
                split_mono: false,
                bext: false,
                threads,
            };
            let e = run(&source, &out, &opts, &mut io::sink()).unwrap_err();
            assert_eq!(not_taken_back(&e), Vec::<String>::new(), "{threads}");
            assert_eq!(std::fs::read(&out).unwrap(), b"old");
        }
        let first = dir.join("f.p0.wav");
        let _hold = old(&first);
        std::fs::create_dir_all(dir.join("f.p1.wav").join("inside")).unwrap();
        let form = crate::output::PcmForm::of(crate::output::Container::Wav);
        let e = run_every(
            &source,
            &dir.join("f.wav"),
            form,
            Order::Interchange,
            false,
            OnBurst::Mute,
            false,
            &mut io::sink(),
        )
        .unwrap_err();
        assert_eq!(not_taken_back(&e), Vec::<String>::new());
        assert_eq!(std::fs::read(&first).unwrap(), b"old");
        // the three files that were there, and the folder
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
        drop(_hold);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A decode that cannot go on says where what it wrote is with its error,
    /// and not on standard error: a caller of the library has no other way to
    /// know.
    #[test]
    fn r19_a_decode_that_cannot_go_on_hands_over_where_its_output_is() {
        let dir = std::env::temp_dir().join(format!("oadec-run-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut stream =
            include_bytes!("../../oadec-cli/tests/fixtures/truehd-51-88k.thd").to_vec();
        let middle = stream.len() / 2;
        for b in &mut stream[middle..middle + 40] {
            *b ^= 0x5A;
        }
        let source = Source::memory("damaged", stream);
        for threads in [1, 2] {
            let opts = Options {
                presentation: None,
                format: Format::Wav,
                order: Order::Interchange,
                keep_duplicates: false,
                start: None,
                on_error: OnError::Stop,
                on_burst: OnBurst::Mute,
                fill_missing: false,
                sample_format: None,
                split_mono: false,
                bext: false,
                threads,
            };
            let out = dir.join(format!("a{threads}.wav"));
            let e = run(&source, &out, &opts, &mut io::sink()).unwrap_err();
            let partial = dir.join(format!("a{threads}.partial.wav"));
            assert!(partial.metadata().unwrap().len() > 1000, "{threads}");
            let line = format!(
                "warning: the output is partial (the decode could not go on): {}",
                partial.display()
            );
            assert_eq!(crate::output::not_taken_back(&e), [line], "{threads}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The `bext` chunk holds EBU Tech 3285's fields at their offsets:
    /// the originator, the time reference split into its low and high
    /// halves, and version 1; every other byte is zero.
    #[test]
    fn r11_p4_a_bext_chunk_holds_its_fields_at_their_offsets() {
        let reference = 0x0001_0002_8000_0003_u64;
        let c = bext_chunk(reference);
        assert_eq!(c.len(), 8 + BEXT_LEN as usize);
        assert_eq!(c[..4], *b"bext");
        assert_eq!(u32::from_le_bytes(c[4..8].try_into().unwrap()), 602);
        let body = &c[8..];
        let at = |from: usize, to: usize| &body[from..to];
        assert!(at(0, 256).iter().all(|&b| b == 0), "description");
        assert_eq!(at(256, 261), b"oadec");
        assert!(at(261, 288).iter().all(|&b| b == 0), "originator padding");
        assert!(
            at(288, 338).iter().all(|&b| b == 0),
            "reference, date, time"
        );
        let low = u32::from_le_bytes(at(338, 342).try_into().unwrap());
        let high = u32::from_le_bytes(at(342, 346).try_into().unwrap());
        assert_eq!((low, high), (0x8000_0003, 0x0001_0002));
        assert_eq!(u16::from_le_bytes(at(346, 348).try_into().unwrap()), 1);
        assert!(at(348, 602).iter().all(|&b| b == 0), "UMID and reserved");
    }

    /// A WAVE output with `bext` puts it after `JUNK` and before `fmt `,
    /// and declares its sizes where the longer header puts them, whether
    /// it is finished or dropped; its samples are those of the file
    /// without it.
    #[test]
    fn r11_p4_a_wav_output_with_bext_declares_its_sizes() {
        let dir = std::env::temp_dir().join(format!("oadec-wavbext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let spec = WavSpec {
            channels: 1,
            rate: 48_000,
            mask: 0,
            sample: WavSample::Int24,
        };
        let samples = [1u8, 2, 3, 4, 5, 6];
        let write = |name: &str, bext: Option<u64>, finish: bool| {
            let path = dir.join(name);
            let file = BufWriter::new(File::create(&path).unwrap());
            let mut out = WavOut::create_with(file, spec, bext).unwrap();
            out.write(&samples).unwrap();
            if finish {
                assert!(!out.finish().unwrap());
            } else {
                drop(out);
            }
            std::fs::read(&path).unwrap()
        };
        for finish in [true, false] {
            let plain = write("plain.wav", None, finish);
            let b = write("bext.wav", Some(96_000), finish);
            let more = 8 + BEXT_LEN as usize;
            assert_eq!(b.len(), plain.len() + more);
            assert_eq!(u32_at(&b, 4) as usize, b.len() - 8, "RIFF size");
            assert_eq!(b[12..16], *b"JUNK");
            let at = 12 + 8 + oadec_spatial::DS64_LEN as usize;
            assert_eq!(b[8..at], plain[8..at], "up to the end of JUNK");
            assert_eq!(b[at..at + more], *bext_chunk(96_000));
            assert_eq!(b[at + more..at + more + 4], *b"fmt ");
            let size_at = WAV_DATA_SIZE_POS as usize + more;
            assert_eq!(b[at + more..size_at], plain[at..WAV_DATA_SIZE_POS as usize]);
            assert_eq!(u32_at(&b, size_at), 6, "data size");
            assert_eq!(b[size_at + 4..], plain[WAV_DATA_SIZE_POS as usize + 4..]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A WAVE file of floats past 4 GiB closes as RF64: `ds64` holds its
    /// sizes and its count, and `fact`'s count and `data`'s size say to
    /// look there, with a `bext` chunk before `fmt ` or without one. The
    /// file is told it holds 5 GiB of samples and holds a few: closing it
    /// writes the header only.
    #[test]
    fn r11_p4_a_file_of_floats_closed_as_rf64_counts_in_ds64() {
        let dir = std::env::temp_dir().join(format!("oadec-wavrf64-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let spec = WavSpec {
            channels: 2,
            rate: 48_000,
            mask: 3,
            sample: WavSample::Float32,
        };
        let told = 5u64 << 30;
        let frames = told / 8;
        for bext in [None, Some(96_000)] {
            let path = dir.join("long.wav");
            let file = BufWriter::new(File::create(&path).unwrap());
            let mut out = WavOut::create_with(file, spec, bext).unwrap();
            out.write(&[0; 16]).unwrap();
            let header_len = out.header_len as usize;
            out.data_len = told;
            assert!(out.finish().unwrap(), "RF64");
            let b = std::fs::read(&path).unwrap();
            assert_eq!(b.len(), header_len + 16, "the header only was written");
            assert_eq!(b[..4], *b"RF64");
            assert_eq!(u32_at(&b, 4), u32::MAX, "RIFF size");
            assert_eq!(b[12..16], *b"ds64");
            assert_eq!(u64_at(&b, 20), header_len as u64 + told - 8, "riffSize");
            assert_eq!(u64_at(&b, 28), told, "dataSize");
            assert_eq!(u64_at(&b, 36), frames, "sampleCount");
            let more = bext.map_or(0, |_| 8 + BEXT_LEN as usize);
            let at = 12 + 8 + oadec_spatial::DS64_LEN as usize;
            if let Some(reference) = bext {
                assert_eq!(b[at..at + more], *bext_chunk(reference));
            }
            let fact = at + more + 48;
            assert_eq!(b[at + more..at + more + 4], *b"fmt ");
            assert_eq!(b[fact..fact + 8], wave_fact_chunk(0)[..8]);
            assert_eq!(u32_at(&b, fact + 8), u32::MAX, "fact: look in ds64");
            assert_eq!(b[header_len - 8..header_len - 4], *b"data");
            assert_eq!(u32_at(&b, header_len - 4), u32::MAX, "data size");
            assert_eq!(header_len, WAV_HEADER_LEN as usize + 12 + more);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
