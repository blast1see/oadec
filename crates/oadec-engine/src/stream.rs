//! Decoding a stream as its bytes arrive.
//!
//! The other calls of the engine take a [`Source`](crate::source::Source),
//! which opens again at its beginning as often as it is asked: a command
//! looks at the first bytes to tell the codecs apart, runs the checks of
//! `verify` over the whole stream on a thread of their own, and decodes in a
//! pass of its own beside them. A pipe can be read once, so standard input
//! used to be taken into memory whole before a command began.
//!
//! What is here reads a stream once. The bytes are framed into access units
//! or syncframes as they come, and every unit is handed to the checks of
//! `verify` and to the decode alike: there is no second pass, no source
//! opened again, and nothing read ahead of the decode but what tells the
//! codecs apart, which is [`LOOK_AHEAD`] bytes at most. What a decode has
//! made is handed to a [`StreamSink`] unit by unit, so the first samples are
//! out before the stream has ended.
//!
//! There are two doors, and the second stands on the first:
//!
//! - [`StreamDecoder`] is pushed bytes in pieces of any size, by a caller
//!   that has them from somewhere the engine does not know: a socket, a
//!   demultiplexer, a buffer of its own. What comes out does not depend on
//!   where the pieces were cut.
//! - [`decode_reader`] reads a [`Read`] to its end on a thread of its own
//!   and pushes what it read, with a bounded queue between the two: a sink
//!   that is slow holds the reader back, and the queue never holds more
//!   than [`QUEUE_PIECES`] pieces of [`PIECE`] bytes.
//!
//! What is decoded, and what is found wrong, is what a decode of the same
//! bytes from a file gives: the decode of a TrueHD stream runs the checks of
//! `verify` on the units it decodes, on a thread of their own, and an AC-3
//! family stream is checked by the pass that decodes it. A finding of the
//! checks is told when the unit it is in is told, before the samples of that
//! unit, so what a sink is told, and in what order, is the same on every run
//! whatever the threads did.
//!
//! The output of a stream is one layout from its first unit to its last. A
//! receiver of headerless samples cannot be told that the width changed, so
//! a change of the channels or the sampling frequency is an event of its own
//! ([`StreamEvent::ConfigChange`]) and [`LayoutChange`] says what is done at
//! it: the output ends there, or the codec keeps the layout of the first
//! unit where it can.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use oadec_diag::{Rule, Tally};
use oadec_eac3::FrameInput;
use oadec_truehd::{Extractor, Unit};

use crate::api::{
    CORE_DECODE_IS_AC3, DECORRELATE_IS_AC3_SAMPLES, DROP_DELAY_IS_AC3_SAMPLES,
    KEEP_DUPLICATES_IS_TRUEHD, ON_ERROR_IS_TRUEHD, OnError, PRESENTATION_IS_TRUEHD,
    PROGRAMME_IS_AC3, PcmOptions, START_IS_TRUEHD_SAMPLES, THREADS_NOTHING_TO_DO,
};
use crate::calls::{Format, refusal};
use crate::decode::{self, ConfigStop, Delivery, Taken, WavSample, WavSpec};
use crate::eac3::{self, RateStop, Split, Splitter, Walk};
use crate::fill::Budget;
use crate::input::PassSummary;
use crate::integrity::{Findings, Verdict};
use crate::scan::Scan;
use crate::source::{Walking, Watcher};
use crate::threads::{Handed, Sections};
use crate::vouch::{Ear, Lookout};

/// How many bytes [`decode_reader`] reads at a time, and the size of one
/// piece in its queue.
pub const PIECE: usize = 64 << 10;

/// How many pieces the queue of [`decode_reader`] holds at most. With
/// [`PIECE`] that is a megabyte between the reader and the decode, whatever
/// the length of the stream.
pub const QUEUE_PIECES: usize = 16;

/// How long [`decode_reader`] waits for the next piece before it has a decode
/// on threads come to everything read so far: longer than a program takes
/// that writes as fast as it can, and shorter than anyone waits for.
const PATIENCE: Duration = Duration::from_millis(20);

/// The most a stream is read ahead of its decode to tell the codecs apart:
/// what a decode of a file reads of its head to do the same.
pub const LOOK_AHEAD: usize = eac3::SNIFF_BYTES;

/// Access units the checks of a TrueHD stream may be behind its decode, and
/// decoded units that may wait for them to catch up.
const UNITS_AHEAD: usize = 1024;

/// Access units handed to the checks at a time. A unit is a few hundred
/// bytes and there are 1 200 of them in a second of audio: one by one, the
/// two threads spent more time waking each other than checking.
const BATCH: usize = 64;

/// What [`LayoutChange::Fixed`] on a TrueHD stream is told.
pub const FIXED_LAYOUT_IS_EAC3: &str = "--on-layout-change fixed keeps the layout of the first \
     frame group of an E-AC-3 programme by writing silence in the channels a group does not \
     carry; a TrueHD decoder has no such layout to keep, so a TrueHD stream takes stop";

/// What a policy for a change of layout with an object output is told.
pub const LAYOUT_CHANGE_IS_SAMPLES: &str = "--on-layout-change says what a decode to samples \
     does when the channels or the sampling frequency change: it applies to --format pcm, wav, \
     caf or w64, and split to --format damf or adm as well";

/// What is done when the channels or the sampling frequency of a stream
/// change in the middle of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutChange {
    /// The output ends at the unit that changed, and the run is not clean
    /// (exit 7). Whoever receives headerless samples could not tell the new
    /// width from the old, so this is what a stream to standard output does
    /// when nothing else is asked. An E-AC-3 group whose channels differ
    /// because of damage in it is no change: it is taken as under `Fixed`.
    Stop,
    /// The output keeps the layout of the first unit where the codec offers
    /// it: an E-AC-3 programme writes silence in the channels a frame group
    /// does not carry, as a decode to a file always has. A TrueHD stream has
    /// no such layout and refuses it. The change is still a fault (exit 7).
    /// No output holds two sampling frequencies, so that at a change of it an
    /// AC-3 family stream ends as under `Stop`.
    Fixed,
    /// The samples go on in the layout the stream changed to, and the sink
    /// is told so by [`StreamEvent::ConfigChange`] with the new layout, so
    /// that it can begin anew: a writer of files writes the next part. A
    /// TrueHD presentation a change takes away ends there, told with no new
    /// layout, and the change that brings it back is told as any other. A
    /// change the stream signals and the decode followed is not a fault of
    /// what was delivered.
    Split,
}

impl LayoutChange {
    /// What the policy is called on the command line and in a report.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Fixed => "fixed",
            Self::Split => "split",
        }
    }
}

/// What a decode of a stream as it arrives is asked.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    /// What reports and messages call the stream: `<stdin>` for standard
    /// input, its path for a file.
    pub name: String,
    /// How the samples are decoded, as for a decode of a source.
    pub pcm: PcmOptions,
    /// What is done at a change of layout. `None` is what a decode to a file
    /// has always done: a TrueHD stream ends its output there, and an AC-3
    /// family stream keeps its layout.
    pub on_layout_change: Option<LayoutChange>,
    /// The samples go into a WAVE stream or file, which names its channels:
    /// a TrueHD channel its mask has no bit for is warned about.
    pub wave: bool,
    /// The samples go into a file of each channel (`--split-mono`), each
    /// with its channel's own speaker bit: what is warned of is the channels
    /// whose files have none, and not the mask of the whole.
    pub split: bool,
    /// Who is told how far the decode has read; nobody where `None`.
    pub watcher: Option<Arc<dyn Watcher>>,
    /// The length of the stream where it is known, for the watcher.
    pub size: Option<u64>,
}

impl StreamOptions {
    /// The options a decode of `name` has when it is given none: the
    /// default samples, headerless, and the output ends at a change of
    /// layout.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pcm: PcmOptions::default(),
            on_layout_change: Some(LayoutChange::Stop),
            wave: false,
            split: false,
            watcher: None,
            size: None,
        }
    }
}

/// The shape of the samples a decode writes: as many channels in every
/// sample, in the order they are written, and the format of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Channels in every sample.
    pub channels: u16,
    /// The WAVE `dwChannelMask` of the channels in the order they are
    /// written; 0 where a channel has no bit.
    pub mask: u32,
    /// 24-bit integers (TrueHD, MLP) or 32-bit floats (AC-3, E-AC-3).
    pub sample: WavSample,
}

impl Layout {
    /// Bytes of one sample of every channel.
    #[must_use]
    pub const fn frame_bytes(self) -> usize {
        self.channels as usize * self.sample.bytes()
    }

    /// The WAVE `fmt ` of samples of this shape at `rate`.
    #[must_use]
    pub const fn spec(self, rate: u32) -> WavSpec {
        WavSpec {
            channels: self.channels,
            rate,
            mask: self.mask,
            sample: self.sample,
        }
    }
}

/// Something the checks or the decode found wrong in one unit of the stream.
///
/// The checks of `verify` count a rule over the whole stream and list its
/// first findings; this is one of those listed, said when the unit it is in
/// is told. The order of the findings of a stream is the order of its units,
/// and within a unit the order of the catalog of rules, whatever thread found
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The unit it is in: the access unit or the frame group, counted from 0.
    /// A finding of the end of the stream is in the unit after the last.
    pub unit: u64,
    /// Where it is in the stream: the byte the check points at, or where its
    /// unit starts.
    pub byte_offset: u64,
    /// The rule, as `oadec rules` names it.
    pub rule: String,
    /// What was found, as `verify` lists it.
    pub message: String,
}

/// What a decode says while it runs, besides its samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// The first unit has decoded and the output begins: what the stream is
    /// and the shape of the samples that follow.
    Opened {
        /// The syntax of the stream.
        format: Format,
        /// The shape of every sample until a change of layout.
        layout: Layout,
        /// The sampling frequency, in hertz.
        rate: u32,
        /// The names of the channels in the order written, as the summary
        /// prints them: what the files of a split output are named by.
        names: Vec<String>,
        /// The WAVE speaker bit of each channel as a mask, zero where WAVE
        /// has none: what each file of a split output is marked with.
        masks: Vec<u32>,
        /// The sample of the stream the output begins at, counted from its
        /// first: 0, or where `--start` began a TrueHD decode. What the time
        /// reference of a `bext` chunk is ([`crate::decode::bext_chunk`]).
        first_sample: u64,
    },
    /// The channels or the sampling frequency changed at a unit. With
    /// [`LayoutChange::Stop`] nothing of that unit or after it is written.
    ConfigChange {
        /// The unit that changed, counted from 0.
        unit: u64,
        /// Where it starts in the stream.
        byte_offset: u64,
        /// What changed, as a phrase ("the sampling frequency").
        what: String,
        /// What was done at it.
        policy: LayoutChange,
        /// The shape of the output before the change.
        old: Layout,
        /// The sampling frequency before the change.
        old_rate: u32,
        /// The shape after it, where the decode knows it: a TrueHD decode
        /// that stops does not decode the unit that changed, and the AC-3
        /// family decoder does not say which channels a group it fills with
        /// silence carried.
        new: Option<Layout>,
        /// The sampling frequency after it, where the decode knows it.
        new_rate: Option<u32>,
        /// The names of the channels after it, in the order written, where
        /// the decode knows them (as [`StreamEvent::Opened`] has them):
        /// what the files of a split output of the part after a change
        /// are named by. Empty where `new` is `None`.
        new_names: Vec<String>,
        /// The WAVE speaker bit of each channel after it, as
        /// [`StreamEvent::Opened`] has them; empty where `new` is `None`.
        new_masks: Vec<u32>,
        /// The samples left out of the output here, where the decoder begins
        /// anew with its delay ([`PcmOptions::drop_decoder_delay`]).
        dropped_delay: u64,
    },
    /// Something found wrong.
    Finding(Finding),
    /// A line the decode has to say, such as the warning for a channel a
    /// WAVE mask has no bit for: what a decode to a file says on stderr.
    Remark(String),
}

/// The samples of one unit, in the shape the [`StreamEvent::Opened`] before
/// them said.
#[derive(Debug, Clone, Copy)]
pub struct PcmFrame<'a> {
    /// The unit they were decoded from, counted from 0.
    pub unit: u64,
    /// Every channel of every sample in turn, little-endian: the bytes a
    /// headerless file of the decode holds. Empty where every sample of the
    /// unit was left out ([`PcmOptions::drop_decoder_delay`]).
    pub bytes: &'a [u8],
}

/// What a [`StreamSink`] gives back: [`anyhow::Result`], named here for a
/// sink whose crate does not use `anyhow` itself.
pub type SinkResult = Result<()>;

/// Where a decode of a stream as it arrives writes what it makes.
///
/// It is told [`StreamEvent::Opened`] before the first samples, every event
/// in the order of the units it belongs to, and the samples of each unit
/// after the events of that unit. What it hands back as an error ends the
/// decode with that error: a receiver that went away, for one.
pub trait StreamSink {
    /// Something the decode has to say.
    ///
    /// # Errors
    /// Whatever the sink cannot do with it.
    fn event(&mut self, event: &StreamEvent) -> Result<()>;

    /// The samples of a unit.
    ///
    /// # Errors
    /// Whatever the sink cannot do with them.
    fn pcm(&mut self, frame: PcmFrame<'_>) -> Result<()>;

    /// The decode is about to wait for more of the stream: what the sink
    /// holds back is to go out now. [`decode_reader`] says it whenever its
    /// queue is empty; a sink that holds nothing back has nothing to do.
    ///
    /// # Errors
    /// Whatever the sink cannot do.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// How the queues of a decode were used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueueStats {
    /// The most pieces the queue of [`decode_reader`] may hold; 0 where the
    /// bytes were pushed.
    pub bound: usize,
    /// The most pieces it held at once.
    pub high_water: usize,
    /// The most decoded units of a TrueHD stream that may wait for their
    /// checks; 0 for an AC-3 family stream, which nothing waits in.
    pub units_bound: usize,
    /// The most that waited at once.
    pub units_high_water: usize,
}

/// What a decode of a stream as it arrives came to.
#[derive(Debug)]
pub struct StreamEnd {
    /// The syntax of the stream.
    pub format: Format,
    /// Everything found wrong with what was delivered, by the checks of
    /// `verify` and by the decode: the verdict is the exit code of `decode`.
    pub findings: Findings,
    /// Samples written, per channel.
    pub samples: u64,
    /// Units framed: access units, or frame groups.
    pub units: u64,
    /// Bytes of the stream that were read.
    pub bytes: u64,
    /// How the queue between the reader and the decode was used; the
    /// default where the bytes were pushed.
    pub queue: QueueStats,
    /// The rules with findings beyond those listed, and their number.
    unlisted: Vec<(&'static str, u64)>,
    told: Told,
}

/// What the summary of a decode is drawn from.
#[derive(Debug)]
enum Told {
    TrueHd {
        summary: Box<decode::Summary>,
        stopped: Option<ConfigStop>,
        elapsed: f64,
    },
    Ac3 {
        report: Box<eac3::Report>,
        stopped: Option<Ended>,
    },
}

/// Where the output of an AC-3 family stream ended before the stream did.
#[derive(Debug, Clone, Copy)]
enum Ended {
    /// The channels changed at a frame group, at a byte.
    Channels(u64, u64),
    Rate(RateStop),
}

impl StreamEnd {
    /// The rules with findings the sink was not told of, as the list of a
    /// rule is bounded, and the number of them.
    #[must_use]
    pub fn unlisted(&self) -> &[(&'static str, u64)] {
        &self.unlisted
    }

    /// Samples saturated during the TrueHD delivery, before output conversion.
    #[must_use]
    pub fn clipped_samples(&self) -> u64 {
        match &self.told {
            Told::TrueHd { summary, .. } => summary.clipped,
            Told::Ac3 { .. } => 0,
        }
    }

    /// The verdict of the decode.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        self.findings.verdict()
    }

    /// What the experimental decorrelation of an AC-3 family decode did, as
    /// its report says it; `None` where it was off and for a TrueHD stream.
    #[must_use]
    pub fn decorrelation(&self) -> Option<serde_json::Value> {
        match &self.told {
            Told::Ac3 { report, .. } => report.decorrelation(),
            Told::TrueHd { .. } => None,
        }
    }

    /// The samples of the decoder's delay left out of an AC-3 family output,
    /// per channel; 0 where none were.
    #[must_use]
    pub fn dropped_delay(&self) -> u64 {
        match &self.told {
            Told::Ac3 { report, .. } => report.dropped_delay(),
            Told::TrueHd { .. } => 0,
        }
    }

    /// Accepted E-AC-3 syncframes whose body was concealed after a CRC failure.
    #[must_use]
    pub fn crc_concealed_syncframes(&self) -> u64 {
        match &self.told {
            Told::Ac3 { report, .. } => report.crc_concealed_syncframes(),
            Told::TrueHd { .. } => 0,
        }
    }

    /// Samples per channel of silence for damaged E-AC-3 syncframes that a
    /// decode left out, more than the syncframes have room for.
    #[must_use]
    pub fn silence_left_out_samples(&self) -> u64 {
        match &self.told {
            Told::Ac3 { report, .. } => report.silence_left_out_samples(),
            Told::TrueHd { .. } => 0,
        }
    }

    /// Writes the delivery's findings, including whether concealment produced audio.
    pub fn report_findings(&self, err: &mut dyn Write) -> io::Result<Verdict> {
        if matches!(&self.told, Told::Ac3 { report, .. } if report.conceals()) {
            eac3::report_concealment(&self.findings, self.samples > 0, false, err)
        } else {
            self.findings.report(err)
        }
    }

    /// Writes what a decode of the same stream from a file says of it: the
    /// summary of a TrueHD decode to `err`, and the report of the pass of an
    /// AC-3 family decode to `out`, with where the output ended if it ended
    /// early.
    ///
    /// # Errors
    /// What writing gives.
    pub fn print_summary(&self, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
        match &self.told {
            Told::TrueHd {
                summary,
                stopped,
                elapsed,
            } => {
                if let Some(stop) = stopped {
                    stop.print(self.samples, err)?;
                }
                decode::print_summary(summary, *elapsed, err)
            }
            Told::Ac3 { report, stopped } => {
                match stopped {
                    Some(Ended::Channels(group, offset)) => writeln!(
                        err,
                        "stopped at frame group {group} (byte {offset}): the channels of the \
                         programme changed; {} samples written",
                        self.samples
                    )?,
                    Some(Ended::Rate(stop)) => stop.print(self.samples, err)?,
                    None => {}
                }
                report.print(false, out, err)
            }
        }
    }
}

/// A decode that is pushed the bytes of a stream as they arrive.
///
/// The bytes may be cut anywhere: a unit that is not whole yet waits for the
/// rest, and what comes out is the same whatever the pieces were.
///
/// A call that ends with an error ends the decode: every call after it,
/// [`push`](Self::push), [`flush`](Self::flush) and
/// [`finish`](Self::finish), gives an error too, and nothing more is told.
#[derive(Debug)]
pub struct StreamDecoder {
    options: StreamOptions,
    started: Instant,
    /// Bytes pushed so far.
    pushed: u64,
    /// What came before the codec was told apart.
    head: Vec<u8>,
    codec: Option<Codec>,
    walking: Walking,
    /// A call ended with an error.
    failed: bool,
    /// What the checks of a TrueHD stream wait on before each batch, and
    /// what the decode tells of its units: for a test that holds the checks
    /// back. Never set outside the tests.
    gate: Option<Arc<Gate>>,
    /// The members of a decode of every one ([`decode_reader_every`]);
    /// `None` for a decode of one.
    every: Option<Every>,
}

/// Holds the checks of a TrueHD stream back until a test lets them go, and
/// hears from the decode how far it has gone: a test of the bound on the
/// units that wait for the checks, which waits on these and on no clock.
#[derive(Debug, Default)]
struct Gate {
    state: std::sync::Mutex<GateState>,
    changed: std::sync::Condvar,
}

/// What a [`Gate`] has been told. Only a test reads it.
#[derive(Debug, Default, Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
struct GateState {
    /// The checks may take their units.
    open: bool,
    /// Units decoded so far.
    decoded: u64,
    /// Units that wait for their checks, as of the last one decoded.
    waiting: usize,
    /// The most units that ever waited at once.
    most: usize,
    /// The decode has had to wait for the checks before the end of the
    /// stream.
    held: bool,
}

impl Gate {
    fn tell(&self, change: impl FnOnce(&mut GateState)) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut state);
        self.changed.notify_all();
    }

    /// The checks wait here, before each batch, until the gate is open.
    fn pass(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !state.open {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// One more unit is decoded, and `waiting` wait for their checks.
    fn decoded(&self, waiting: usize) {
        self.tell(|state| {
            state.decoded += 1;
            state.waiting = waiting;
            state.most = state.most.max(waiting);
        });
    }

    /// The decode waits for the checks with units still to come.
    fn held(&self) {
        self.tell(|state| state.held = true);
    }
}

#[derive(Debug)]
enum Codec {
    TrueHd(Box<TrueHd>),
    Ac3(Box<Ac3>),
}

/// A [`StreamSink`] as the one member of a decode of one: what the codecs
/// tell their members goes to it, whatever the member.
struct One<'a>(&'a mut dyn StreamSink);

impl std::fmt::Debug for One<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("One")
    }
}

impl EverySink for One<'_> {
    fn open(&mut self, _: u8) -> Result<()> {
        Ok(())
    }

    fn event(&mut self, _: u8, event: &StreamEvent) -> Result<()> {
        self.0.event(event)
    }

    fn pcm(&mut self, _: u8, frame: PcmFrame<'_>) -> Result<()> {
        self.0.pcm(frame)
    }

    fn flush(&mut self) -> Result<()> {
        self.0.flush()
    }
}

impl StreamDecoder {
    /// A decode that has been pushed nothing yet.
    #[must_use]
    pub fn new(options: StreamOptions) -> Self {
        let walking = Walking::of(
            options.watcher.as_ref(),
            "reading",
            options.size.unwrap_or(0),
        );
        Self {
            options,
            started: Instant::now(),
            pushed: 0,
            head: Vec::new(),
            codec: None,
            walking,
            failed: false,
            gate: None,
            every: None,
        }
    }

    /// A decode of every member `every` names ([`decode_reader_every`]).
    fn of_every(options: StreamOptions, every: Every) -> Self {
        Self {
            every: Some(every),
            ..Self::new(options)
        }
    }

    /// The same decode with checks held at `gate` until it is open, and a
    /// decode that tells it of every unit.
    #[cfg(test)]
    fn with_held_checks(mut self, gate: Arc<Gate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// The options it was made with.
    #[must_use]
    pub fn options(&self) -> &StreamOptions {
        &self.options
    }

    /// Takes the next bytes of the stream, and writes to `sink` what they
    /// complete.
    ///
    /// # Errors
    /// When the stream cannot be decoded as it was asked, an option that
    /// does not apply to its codec among them, what the sink gives, and
    /// when a call before this one ended with an error.
    pub fn push(&mut self, bytes: &[u8], sink: &mut dyn StreamSink) -> Result<()> {
        self.push_to(bytes, &mut One(sink))
    }

    /// [`Self::push`], told member by member.
    fn push_to(&mut self, bytes: &[u8], sink: &mut dyn EverySink) -> Result<()> {
        self.going()?;
        let pushed = self.push_on(bytes, sink);
        self.failed = pushed.is_err();
        pushed
    }

    fn push_on(&mut self, bytes: &[u8], sink: &mut dyn EverySink) -> Result<()> {
        self.pushed += bytes.len() as u64;
        if let Some(codec) = &mut self.codec {
            return feed(codec, bytes, &mut self.walking, sink);
        }
        self.head.extend_from_slice(bytes);
        if self.head.len() < LOOK_AHEAD {
            return Ok(());
        }
        let head = std::mem::take(&mut self.head);
        let codec = self.codec.insert(self.begin(&head[..LOOK_AHEAD], sink)?);
        feed(codec, &head, &mut self.walking, sink)
    }

    /// The stream has ended: whatever is still held is decoded and written,
    /// a unit cut off by the end is reported as the decode of a file reports
    /// it, and the verdict is drawn.
    ///
    /// # Errors
    /// When the stream held nothing to decode, which is said in the words a
    /// file of the same bytes is told, what the sink gives, and when a call
    /// before this one ended with an error. A stream that held nothing, and
    /// a start past its end, deliver nothing, and the error says so by its
    /// kind: [`crate::Error::NoStream`].
    pub fn finish(self, sink: &mut dyn StreamSink) -> Result<StreamEnd> {
        let mut members = self.finish_members(&mut One(sink))?.members;
        // a decode of one has one member, and fails where it does
        match members.pop() {
            Some((_, MemberEnd::Ended(end))) => Ok(*end),
            Some((_, MemberEnd::Failed { error, .. })) => Err(error),
            None => anyhow::bail!("the decode came to nothing"),
        }
    }

    /// [`Self::finish`], every member: the syntax of the stream, and what
    /// each member came to, by its id in ascending order.
    fn finish_members(mut self, sink: &mut dyn EverySink) -> Result<FinishedMembers> {
        self.going()?;
        let codec = match self.codec.take() {
            Some(codec) => codec,
            None => {
                let head = std::mem::take(&mut self.head);
                let mut codec = self.begin(&head, sink)?;
                feed(&mut codec, &head, &mut self.walking, sink)?;
                codec
            }
        };
        let elapsed = || self.started.elapsed().as_secs_f64();
        let mut finished = match codec {
            Codec::TrueHd(t) => {
                let (format, members) = t.finish(&self.options, self.pushed, sink, elapsed)?;
                FinishedMembers {
                    format,
                    members,
                    unassigned_crc_syncframes: 0,
                }
            }
            Codec::Ac3(a) => a.finish(&self.options, self.pushed, sink, elapsed)?,
        };
        finished.members.sort_by_key(|(id, _)| *id);
        self.walking.finish(self.pushed);
        Ok(finished)
    }

    /// Tells `sink` everything decoded so far: what waits for the checks of
    /// `verify` is waited for. A caller that is about to wait for more of the
    /// stream says it, so that what was decoded is out before then;
    /// [`decode_reader`] does. Nothing else waits for it: what is told is
    /// the same whether it is said or not, and the units of a stretch that
    /// waits for its restart header (`docs/truehd.md`, *After a loss*) go on
    /// waiting.
    ///
    /// # Errors
    /// What the sink gives, and when a call before this one ended with an
    /// error.
    pub fn flush(&mut self, sink: &mut dyn StreamSink) -> Result<()> {
        self.flush_to(&mut One(sink))
    }

    /// [`Self::flush`], told member by member.
    fn flush_to(&mut self, sink: &mut dyn EverySink) -> Result<()> {
        self.going()?;
        let flushed = match &mut self.codec {
            Some(Codec::TrueHd(t)) => t.flush(sink),
            Some(Codec::Ac3(_)) | None => Ok(()),
        };
        self.failed = flushed.is_err();
        flushed
    }

    /// An error where a call before ended with one.
    fn going(&self) -> Result<()> {
        if self.failed {
            anyhow::bail!(
                "the decode of {} ended with an error, and takes nothing more",
                self.options.name
            );
        }
        Ok(())
    }

    /// Tells the codec apart by the first bytes of the stream, and refuses
    /// what the options ask that does not apply to it, in the words a decode
    /// of a file refuses it in.
    fn begin(&self, head: &[u8], sink: &mut dyn EverySink) -> Result<Codec> {
        let pcm = &self.options.pcm;
        if pcm.fills_and_shifts() {
            return Err(refusal(crate::api::FILL_KEEPS_THE_TIME));
        }
        Ok(if eac3::is_eac3_head(head) {
            if self.every == Some(Every::Presentations) {
                return Err(refusal(PRESENTATION_IS_TRUEHD));
            }
            if pcm.on_error.is_some() {
                return Err(refusal(ON_ERROR_IS_TRUEHD));
            }
            if pcm.on_burst.is_some() {
                return Err(refusal(crate::api::ON_BURST_IS_TRUEHD));
            }
            if pcm.start.is_some() {
                return Err(refusal(START_IS_TRUEHD_SAMPLES));
            }
            if pcm.keep_duplicates {
                return Err(refusal(KEEP_DUPLICATES_IS_TRUEHD));
            }
            if pcm.presentation.is_some() {
                return Err(refusal(PRESENTATION_IS_TRUEHD));
            }
            if pcm.threads.is_some() && self.every.is_none() {
                let said = StreamEvent::Remark(THREADS_NOTHING_TO_DO.to_string());
                sink.event(pcm.programme.unwrap_or(0), &said)?;
            }
            Codec::Ac3(Box::new(Ac3::new(
                &self.options,
                self.every == Some(Every::Programmes),
            )))
        } else {
            if pcm.on_crc_error.is_some() {
                return Err(refusal(crate::api::CRC_ERROR_IS_EAC3));
            }
            if self.every == Some(Every::Programmes) {
                return Err(refusal(EVERY_PROGRAMME_IS_AC3));
            }
            if pcm.core_only || !pcm.dither || !pcm.tpnp || pcm.ecpl_full {
                return Err(refusal(CORE_DECODE_IS_AC3));
            }
            if pcm.programme.is_some() {
                return Err(refusal(PROGRAMME_IS_AC3));
            }
            if pcm.decorrelate {
                return Err(refusal(DECORRELATE_IS_AC3_SAMPLES));
            }
            if pcm.drop_decoder_delay {
                return Err(refusal(DROP_DELAY_IS_AC3_SAMPLES));
            }
            if self.options.on_layout_change == Some(LayoutChange::Fixed) {
                return Err(refusal(FIXED_LAYOUT_IS_EAC3));
            }
            Codec::TrueHd(Box::new(TrueHd::new(
                &self.options,
                self.gate.clone(),
                self.every == Some(Every::Presentations),
            )))
        })
    }
}

/// Feeds `bytes` to the decode of the codec told apart.
fn feed(
    codec: &mut Codec,
    bytes: &[u8],
    walking: &mut Walking,
    sink: &mut dyn EverySink,
) -> Result<()> {
    match codec {
        Codec::TrueHd(t) => t.push(bytes, walking, sink),
        Codec::Ac3(a) => a.push(bytes, walking, sink),
    }
}

/// The findings a tally lists that were not told yet.
#[derive(Debug, Default)]
struct Listed {
    told: BTreeMap<&'static str, usize>,
}

impl Listed {
    /// What `tally` lists that was not told before, in the order of the
    /// catalog and then of the listing; a finding with no unit or byte of its
    /// own is in `unit`, at `offset`.
    fn new_in<R: Rule>(&mut self, tally: &Tally<R>, unit: u64, offset: u64) -> Vec<Finding> {
        let mut found = Vec::new();
        for (rule, t) in tally.iter() {
            let id = rule.info().id;
            let told = self.told.entry(id).or_default();
            for f in &t.listed[*told..] {
                found.push(Finding {
                    unit: f.at.unit.unwrap_or(unit),
                    byte_offset: f.at.offset.unwrap_or(offset),
                    rule: id.to_string(),
                    message: f.message.clone(),
                });
            }
            *told = t.listed.len();
        }
        found
    }
}

/// The lines `remarks` holds, as events.
fn remarks(said: &[u8], into: &mut Vec<StreamEvent>) {
    let text = String::from_utf8_lossy(said);
    into.extend(text.lines().map(|l| StreamEvent::Remark(l.to_string())));
}

/// Where a TrueHD delivery writes a unit: kept, to be told in order.
#[derive(Debug, Default)]
struct Kept {
    wave: bool,
    split: bool,
    spec: Option<WavSpec>,
    bytes: Vec<u8>,
    names: Vec<String>,
    masks: Vec<u32>,
    /// The sample of the stream the output begins at.
    first_sample: u64,
}

impl decode::PcmSink for Kept {
    fn states_the_channels(&self) -> bool {
        self.wave
    }

    fn splits(&self) -> bool {
        self.split
    }

    fn channel_names(&mut self, names: &[String], masks: &[u32]) {
        self.names = names.to_vec();
        self.masks = masks.to_vec();
    }

    fn begin(&mut self, spec: WavSpec) -> io::Result<()> {
        self.spec = Some(spec);
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn nothing(&mut self) {}

    fn first_sample(&mut self, sample: u64) {
        self.first_sample = sample;
    }
}

/// One access unit decoded and waiting for its checks.
#[derive(Debug)]
struct Waiting {
    unit: u64,
    /// What each member made of it: its events, and its samples.
    told: Vec<(Vec<StreamEvent>, Vec<u8>)>,
}

/// The checks of `verify` over the units of a TrueHD stream, on a thread of
/// their own.
#[derive(Debug)]
struct Checks {
    to: Option<SyncSender<Vec<Handed>>>,
    from: Receiver<Vec<Vec<Finding>>>,
    thread: Option<std::thread::JoinHandle<Box<Scan>>>,
    /// Units that go to the checks together, once there are [`BATCH`].
    batch: Vec<Handed>,
    /// The findings of each unit the checks have told and the decode has
    /// not, in order.
    found: VecDeque<Vec<Finding>>,
}

impl Checks {
    fn spawn(name: &str, gate: Option<Arc<Gate>>) -> Self {
        let (to, batches) = mpsc::sync_channel::<Vec<Handed>>(UNITS_AHEAD / BATCH);
        let (found, from) = mpsc::channel();
        let name = name.to_string();
        let thread = std::thread::spawn(move || {
            let mut scan = Box::new(Scan::named(
                &name,
                oadec_truehd::Tally::DEFAULT_MAX_PER_RULE,
            ));
            let mut since_major_sync = 0;
            let mut listed = Listed::default();
            for units in batches {
                if let Some(gate) = &gate {
                    gate.pass();
                }
                let mut told = Vec::with_capacity(units.len());
                for unit in &units {
                    let index = scan.units;
                    scan.take_unit(unit, &mut since_major_sync);
                    told.push(listed.new_in(&scan.diag.tally, index, unit.offset));
                }
                if found.send(told).is_err() {
                    break;
                }
            }
            scan
        });
        Self {
            to: Some(to),
            from,
            thread: Some(thread),
            batch: Vec::with_capacity(BATCH),
            found: VecDeque::new(),
        }
    }

    /// The next unit, checked with the units of its batch.
    fn take(&mut self, unit: Handed) -> Result<()> {
        self.batch.push(unit);
        if self.batch.len() >= BATCH {
            self.send()?;
        }
        Ok(())
    }

    /// The units of the batch go to the checks, however many there are.
    fn send(&mut self) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(&mut self.batch, Vec::with_capacity(BATCH));
        let sent = self.to.as_ref().map(|to| to.send(batch));
        if matches!(sent, Some(Ok(()))) {
            Ok(())
        } else {
            Err(self.failed())
        }
    }

    /// The findings of the next unit: waiting for them, or `None` where they
    /// are not in yet. With `all`, the units that wait for a batch are sent
    /// first; without, the next unit is in a batch that was sent, because
    /// more units wait than a batch holds, and a batch is not cut short for
    /// it: once the checks are the slower, cut short they would go one unit
    /// at a time.
    fn next(&mut self, wait: bool, all: bool) -> Result<Option<Vec<Finding>>> {
        if let Some(found) = self.found.pop_front() {
            return Ok(Some(found));
        }
        let told = if wait {
            if all {
                self.send()?;
            }
            self.from.recv().map_err(|_| self.failed())?
        } else {
            match self.from.try_recv() {
                Ok(told) => told,
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => return Err(self.failed()),
            }
        };
        self.found.extend(told);
        Ok(self.found.pop_front())
    }

    /// The scan, once every unit was sent; `None` where it was joined
    /// before. A panic of the checks is the panic of whoever joins them.
    fn join(&mut self) -> Option<Box<Scan>> {
        drop(self.to.take());
        let thread = self.thread.take()?;
        Some(
            thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        )
    }

    /// The thread of the checks ended before its units did: it panicked,
    /// which is told where it is joined.
    fn failed(&mut self) -> anyhow::Error {
        let _ = self.join();
        anyhow::anyhow!("the checks of the stream ended early")
    }
}

impl Drop for Checks {
    fn drop(&mut self) {
        drop(self.to.take());
        if let Some(thread) = self.thread.take() {
            // the decode is on its way out with an error of its own
            let _ = thread.join();
        }
    }
}

/// A TrueHD or MLP stream as it arrives.
///
/// Its units are framed once and checked once; each member, a presentation,
/// is a [`ThdLane`] with a delivery of its own, which is what a decode of
/// that presentation alone has. A decode of one has one lane.
#[derive(Debug)]
struct TrueHd {
    extractor: Extractor,
    opts: decode::Options,
    /// A change of configuration is followed ([`LayoutChange::Split`]).
    follow: bool,
    /// Every presentation the stream carries is a member, and not the one
    /// the options name.
    every: bool,
    /// The samples go into a WAVE stream or file, which names its channels.
    wave: bool,
    /// The samples go into a file of each channel.
    split: bool,
    /// The members, once the first unit has said which they are.
    lanes: Vec<ThdLane>,
    /// The units on their way to the decode: those its threads have, and
    /// those held back after a late one.
    sections: Option<Sections>,
    lookout: Lookout,
    checks: Checks,
    waiting: VecDeque<Waiting>,
    /// Units framed so far.
    units: u64,
    format: Format,
    /// Buffers of samples that were told, to be written into again: a unit
    /// is a few hundred samples, and there are a million of them in an hour.
    spare: Vec<Vec<u8>>,
    /// The most units that waited for their checks at once.
    waiting_high: usize,
    /// What a test holds the checks with, and is told of every unit.
    gate: Option<Arc<Gate>>,
}

/// One presentation of a TrueHD stream as it arrives.
#[derive(Debug)]
struct ThdLane {
    presentation: usize,
    delivery: Delivery,
    opened: Option<(Layout, u32)>,
    kept: Kept,
    said: Vec<u8>,
    /// Its decode could not go on: at which unit, and why. Nothing of it
    /// from that unit on is told.
    failed: Option<(u64, anyhow::Error)>,
}

impl ThdLane {
    fn id(&self) -> u8 {
        self.presentation as u8
    }

    /// Whether what was made of `unit` is still told.
    fn tells(&self, unit: u64) -> bool {
        self.failed.as_ref().is_none_or(|(at, _)| unit < *at)
    }

    /// Decodes `unit`, the `index`th, whose sound is vouched for or not, and
    /// gives back what it came to: the events, and the samples.
    fn take(
        &mut self,
        unit: &Unit,
        sound: bool,
        index: u64,
        format: Format,
        spare: &mut Vec<Vec<u8>>,
    ) -> Result<(Vec<StreamEvent>, Vec<u8>)> {
        let delivery = &mut self.delivery;
        self.kept.bytes.clear();
        self.said.clear();
        let opened_before = self.kept.spec.is_some();
        let taken = delivery.take(unit, sound, &mut self.kept, &mut self.said)?;
        let mut events = Vec::new();
        remarks(&self.said, &mut events);
        if !opened_before && let Some(spec) = self.kept.spec {
            let layout = Layout {
                channels: spec.channels,
                mask: spec.mask,
                sample: spec.sample,
            };
            self.opened = Some((layout, spec.rate));
            events.push(StreamEvent::Opened {
                format,
                layout,
                rate: spec.rate,
                names: self.kept.names.clone(),
                masks: self.kept.masks.clone(),
                first_sample: self.kept.first_sample,
            });
        }
        if taken == Taken::Stopped
            && let (Some(stop), Some((old, old_rate))) = (delivery.stopped, self.opened)
        {
            events.push(StreamEvent::ConfigChange {
                unit: index,
                byte_offset: stop.offset,
                what: stop.what.to_string(),
                policy: LayoutChange::Stop,
                old,
                old_rate,
                new: None,
                new_rate: None,
                new_names: Vec::new(),
                new_masks: Vec::new(),
                dropped_delay: 0,
            });
        }
        if let (Taken::Changed | Taken::Gone, Some((old, old_rate))) = (taken, self.opened) {
            let what = delivery.session.last_change.unwrap_or("the configuration");
            let new = (taken == Taken::Changed)
                .then_some(self.kept.spec)
                .flatten()
                .map(|spec| {
                    (
                        Layout {
                            channels: spec.channels,
                            mask: spec.mask,
                            sample: spec.sample,
                        },
                        spec.rate,
                    )
                });
            events.push(StreamEvent::ConfigChange {
                unit: index,
                byte_offset: unit.offset,
                what: if new.is_some() {
                    what.to_string()
                } else {
                    format!("{what}, and the presentation is not in the new configuration")
                },
                policy: LayoutChange::Split,
                old,
                old_rate,
                new: new.map(|(layout, _)| layout),
                new_rate: new.map(|(_, rate)| rate),
                new_names: if new.is_some() {
                    self.kept.names.clone()
                } else {
                    Vec::new()
                },
                new_masks: if new.is_some() {
                    self.kept.masks.clone()
                } else {
                    Vec::new()
                },
                dropped_delay: 0,
            });
            if let Some(new) = new {
                self.opened = Some(new);
            }
        }
        let pcm = if matches!(taken, Taken::Written | Taken::Changed) {
            let spare = spare.pop().unwrap_or_default();
            std::mem::replace(&mut self.kept.bytes, spare)
        } else {
            Vec::new()
        };
        Ok((events, pcm))
    }
}

impl TrueHd {
    fn new(options: &StreamOptions, gate: Option<Arc<Gate>>, every: bool) -> Self {
        let pcm = &options.pcm;
        Self {
            extractor: Extractor::new(),
            follow: options.on_layout_change == Some(LayoutChange::Split),
            every,
            wave: options.wave,
            split: options.split,
            opts: decode::Options {
                presentation: pcm.presentation,
                format: decode::Format::Pcm,
                order: pcm.order,
                keep_duplicates: pcm.keep_duplicates,
                start: pcm.start,
                on_error: pcm.on_error.unwrap_or(OnError::Conceal),
                on_burst: pcm.on_burst.unwrap_or_default(),
                fill_missing: pcm.fill_missing,
                sample_format: None,
                split_mono: false,
                bext: false,
                threads: pcm.threads.unwrap_or(1),
            },
            lanes: Vec::new(),
            sections: None,
            lookout: Lookout::default(),
            checks: Checks::spawn(&options.name, gate.clone()),
            waiting: VecDeque::new(),
            units: 0,
            format: Format::TrueHd,
            spare: Vec::new(),
            waiting_high: 0,
            gate,
        }
    }

    fn push(
        &mut self,
        bytes: &[u8],
        walking: &mut Walking,
        sink: &mut dyn EverySink,
    ) -> Result<()> {
        self.extractor.push(bytes);
        while let Some(unit) = self.extractor.next_unit()? {
            walking.at(unit.offset);
            self.unit(unit, sink)?;
        }
        Ok(())
    }

    /// The members, told by the first unit: the presentation the options
    /// name, or the default; or every presentation its major sync says the
    /// stream carries itself, each opened in `sink`.
    fn lanes_of(&self, unit: &Unit, sink: &mut dyn EverySink) -> Result<Vec<ThdLane>> {
        let presentations = if self.every {
            let (au, _) = oadec_truehd::AccessUnit::parse(&unit.bytes, None)?;
            let Some(ms) = au.major_sync else {
                anyhow::bail!("the stream does not start with a major sync");
            };
            let config = oadec_truehd::StreamConfig::from_major_sync(&ms)?;
            (0..oadec_truehd::MAX_PRESENTATIONS)
                .filter(|&p| config.presentations.is_carried(p))
                .collect()
        } else {
            vec![
                self.opts
                    .presentation
                    .unwrap_or_else(|| decode::default_presentation_of(Some(unit))),
            ]
        };
        let mut lanes = Vec::with_capacity(presentations.len());
        for presentation in presentations {
            let mut delivery = Delivery::new(&self.opts, presentation)?;
            if self.follow {
                delivery.session.follow_changes();
            }
            let opened = sink.open(presentation as u8);
            lanes.push(ThdLane {
                presentation,
                delivery,
                opened: None,
                kept: Kept {
                    wave: self.wave,
                    split: self.split,
                    ..Kept::default()
                },
                said: Vec::new(),
                failed: None,
            });
            if let Err(e) = opened {
                Self::fail(self.every, lanes.last_mut(), 0, e)?;
            }
        }
        Ok(lanes)
    }

    /// A member could not go on at unit `at`: in a decode of one that is
    /// the end of the decode, and in a decode of every member the end of
    /// that member's.
    fn fail(every: bool, lane: Option<&mut ThdLane>, at: u64, e: anyhow::Error) -> Result<()> {
        match lane {
            Some(lane) if every => {
                lane.failed = Some((at, e));
                Ok(())
            }
            _ => Err(e),
        }
    }

    /// The next unit of the stream, which is decoded now or, on threads,
    /// once what they read ahead is to be had.
    fn unit(&mut self, unit: Unit, sink: &mut dyn EverySink) -> Result<()> {
        if self.lanes.is_empty() {
            if unit.has_major_sync
                && unit.bytes.get(4..8) == Some(&oadec_truehd::sync::SYNC_FBB.to_be_bytes()[..])
            {
                self.format = Format::Mlp;
            }
            self.lanes = self.lanes_of(&unit, sink)?;
            if !self.every {
                let lane = &mut self.lanes[0];
                self.sections = Sections::new(self.opts.threads, lane.presentation);
                if let Some(sections) = &self.sections {
                    lane.delivery.session.take_from(sections.ahead());
                }
            }
        }
        let Some(sections) = &mut self.sections else {
            return self.decode(Handed::Alone(unit), sink);
        };
        sections.push(unit);
        while let Some(unit) = self.sections.as_mut().and_then(Sections::next) {
            self.decode(unit, sink)?;
        }
        Ok(())
    }

    /// Decodes the units that wait for more of the stream, and tells `sink`
    /// everything decoded.
    fn flush(&mut self, sink: &mut dyn EverySink) -> Result<()> {
        while let Some(unit) = self.sections.as_mut().and_then(Sections::next_of_all) {
            self.decode(unit, sink)?;
        }
        self.tell(sink, true)
    }

    /// Decodes `unit`, or holds it back for the restart header that says
    /// whether a late one follows units that are missing.
    fn decode(&mut self, unit: Handed, sink: &mut dyn EverySink) -> Result<()> {
        let goes_on = |lane: &&ThdLane| lane.failed.is_none();
        let sessions = self.lanes.iter().filter(goes_on);
        let late = sessions
            .map(|lane| &lane.delivery.session)
            .any(|session| session.is_late(&unit));
        let copy = |lane: &ThdLane| Some(lane).filter(goes_on)?.delivery.session.copy();
        let ear = || Ear::of(self.lanes.iter().map(copy).collect());
        let Some(ready) = self.lookout.hear(&unit, late, ear) else {
            return self.decode_now(unit, 0, sink);
        };
        for (unit, sound) in ready {
            self.decode_now(Handed::Alone(unit), sound, sink)?;
        }
        Ok(())
    }

    /// Decodes `unit`, whose sound is vouched for in the members `sound`
    /// says, a bit each.
    fn decode_now(&mut self, unit: Handed, sound: u8, sink: &mut dyn EverySink) -> Result<()> {
        let index = self.units;
        self.units += 1;
        let mut told = Vec::with_capacity(self.lanes.len());
        for k in 0..self.lanes.len() {
            let lane = &mut self.lanes[k];
            if lane.failed.is_some() {
                told.push((Vec::new(), Vec::new()));
                continue;
            }
            match lane.take(
                &unit,
                sound & 1 << k != 0,
                index,
                self.format,
                &mut self.spare,
            ) {
                Ok(made) => told.push(made),
                Err(e) => {
                    if !self.every {
                        // what was decoded before goes out before the error
                        // does
                        self.tell(sink, true)?;
                        return Err(e);
                    }
                    self.lanes[k].failed = Some((index, e));
                    told.push((Vec::new(), Vec::new()));
                }
            }
        }
        self.waiting.push_back(Waiting { unit: index, told });
        self.waiting_high = self.waiting_high.max(self.waiting.len());
        if let Some(gate) = &self.gate {
            gate.decoded(self.waiting.len());
        }
        // decoded, the unit goes to the checks
        self.checks.take(unit)?;
        self.tell(sink, false)
    }

    /// Tells `sink` every unit whose checks are in, in order: of each
    /// member, its findings, its events, its samples. With `all`, or with
    /// too many units waiting, it waits for the checks.
    fn tell(&mut self, sink: &mut dyn EverySink, all: bool) -> Result<()> {
        while !self.waiting.is_empty() {
            let wait = all || self.waiting.len() > UNITS_AHEAD;
            if wait
                && !all
                && let Some(gate) = &self.gate
            {
                gate.held();
            }
            let Some(found) = self.checks.next(wait, all)? else {
                return Ok(());
            };
            let Some(unit) = self.waiting.pop_front() else {
                return Ok(());
            };
            for (k, (events, pcm)) in unit.told.into_iter().enumerate() {
                if !self.lanes[k].tells(unit.unit) {
                    continue;
                }
                let id = self.lanes[k].id();
                let told = tell_unit(sink, id, &found, &events, unit.unit, &pcm);
                if let Err(e) = told {
                    let at = unit.unit;
                    Self::fail(self.every, self.lanes.get_mut(k), at, e)?;
                }
                if !pcm.is_empty() && self.spare.len() < BATCH {
                    let mut spare = pcm;
                    spare.clear();
                    self.spare.push(spare);
                }
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        options: &StreamOptions,
        pushed: u64,
        sink: &mut dyn EverySink,
        elapsed: impl Fn() -> f64,
    ) -> Result<(Format, Vec<(u8, MemberEnd)>)> {
        let (rest, trailing_bytes) = self.extractor.finish()?;
        for unit in rest {
            self.unit(unit, sink)?;
        }
        self.flush(sink)?;
        for (unit, sound) in self.lookout.end() {
            self.decode_now(Handed::Alone(unit), sound, sink)?;
        }
        self.tell(sink, true)?;
        let pass = PassSummary {
            stats: self.extractor.stats,
            trailing_bytes,
            final_gap: self.extractor.take_gap(),
            file_bytes: pushed,
        };
        let mut scan = self
            .checks
            .join()
            .ok_or_else(|| anyhow::anyhow!("the checks of the stream ended early"))?;
        let mut listed = Listed::default();
        // what was told already is told again by nobody
        let _ = listed.new_in(&scan.diag.tally, 0, 0);
        scan.finish(pass);
        let last = listed.new_in(&scan.diag.tally, self.units, pushed);
        for k in 0..self.lanes.len() {
            if !self.lanes[k].tells(self.units) {
                continue;
            }
            let id = self.lanes[k].id();
            let told: Result<()> = last
                .iter()
                .try_for_each(|f| sink.event(id, &StreamEvent::Finding(f.clone())));
            if let Err(e) = told {
                let at = self.units;
                Self::fail(self.every, self.lanes.get_mut(k), at, e)?;
            }
        }
        let mut unlisted = Vec::new();
        crate::verify::visit_unlisted(&scan.diag.tally, |kind, count| {
            unlisted.push((kind, count));
        });
        decode::stream_timing(&scan, sink, self.lanes.first().map(ThdLane::id))?;
        let check = crate::verify::truehd_check_of(*scan, self.follow);
        if self.lanes.is_empty() {
            return Err(crate::info::no_stream_named(&options.name));
        }
        let elapsed = elapsed();
        let mut members = Vec::with_capacity(self.lanes.len());
        for lane in self.lanes {
            let id = lane.id();
            let delivery = lane.delivery;
            if let Some((_, error)) = lane.failed {
                members.push((
                    id,
                    MemberEnd::Failed {
                        error,
                        samples: delivery.samples,
                    },
                ));
                continue;
            }
            if delivery.session.stats().is_none() {
                // a start that was never reached delivers nothing either,
                // and is told so by its own cause
                let error = match delivery.session.start_never_reached() {
                    Some(complaint) => crate::calls::no_stream(complaint),
                    None => crate::info::no_stream_named(&options.name),
                };
                members.push((id, MemberEnd::Failed { error, samples: 0 }));
                continue;
            }
            let summary = delivery.session.summary();
            let mut findings = decode::truehd_findings(&pass, summary.stats.as_ref(), &check);
            findings.note(summary.clipped, "samples clipped to 24 bits");
            decode::note_concealment(&summary.concealment, &mut findings);
            if let Some(stop) = &delivery.stopped {
                stop.note(&mut findings);
            }
            let end = StreamEnd {
                format: self.format,
                findings,
                samples: delivery.samples,
                units: self.units,
                bytes: pushed,
                queue: QueueStats {
                    units_bound: UNITS_AHEAD + 1,
                    units_high_water: self.waiting_high,
                    ..QueueStats::default()
                },
                unlisted: unlisted.clone(),
                told: Told::TrueHd {
                    summary: Box::new(summary),
                    stopped: delivery.stopped,
                    elapsed,
                },
            };
            members.push((id, MemberEnd::Ended(Box::new(end))));
        }
        Ok((self.format, members))
    }
}

/// Tells member `id` of `sink` what one unit, the `unit`th, came to: the
/// findings of its checks, its events, its samples.
fn tell_unit(
    sink: &mut dyn EverySink,
    id: u8,
    found: &[Finding],
    events: &[StreamEvent],
    unit: u64,
    pcm: &[u8],
) -> Result<()> {
    for f in found {
        sink.event(id, &StreamEvent::Finding(f.clone()))?;
    }
    for e in events {
        sink.event(id, e)?;
    }
    if !pcm.is_empty() {
        sink.pcm(id, PcmFrame { unit, bytes: pcm })?;
    }
    Ok(())
}

/// What the frame groups of an AC-3 family stream come to, kept to be told
/// in order.
#[derive(Debug)]
struct Groups {
    core_only: bool,
    order_kind: decode::Order,
    policy: LayoutChange,
    /// The samples go into a WAVE stream or file, which names its channels,
    /// and into a file of each channel ([`StreamOptions`]).
    wave: bool,
    split: bool,
    opened: Option<(Layout, u32)>,
    order: Vec<usize>,
    /// The channels the output began with, or began anew with at a split,
    /// which a group is fitted to (`eac3::fit_channels`); and the silence of
    /// a channel a later core does not carry.
    channels: Vec<oadec_eac3::ChannelLoc>,
    silence: Vec<f32>,
    changed: bool,
    /// The channels of the core of the group it opened with, and how many
    /// substreams that has.
    first: Option<(u8, bool, usize)>,
    /// The channels of the core of the group before.
    core: Option<(u8, bool)>,
    /// Where the groups begin of which a frame has damage behind it, or in
    /// its own header, for a stream that ends at a change of the layout: that
    /// one of them lacks a dependent, or has one more, is none.
    damaged: VecDeque<u64>,
    stopped: Option<Ended>,
    delay: eac3::Delay,
    samples: u64,
    groups: u64,
    /// What the groups of the frame being taken came to.
    told: Vec<Out>,
}

/// What a frame group came to: an event, or the samples of a group.
#[derive(Debug)]
enum Out {
    Event(StreamEvent),
    Pcm(u64, Vec<u8>, u64, usize),
}

impl Out {
    fn tell(self, id: u8, sink: &mut dyn EverySink) -> Result<()> {
        match self {
            Self::Event(event) => sink.event(id, &event),
            Self::Pcm(unit, bytes, leading, channels) => {
                eac3::pcm_silence(leading, channels, |bytes| {
                    sink.pcm(id, PcmFrame { unit, bytes })
                })?;
                sink.pcm(
                    id,
                    PcmFrame {
                        unit,
                        bytes: &bytes,
                    },
                )
            }
        }
    }
}

impl Groups {
    fn event(&mut self, event: StreamEvent) {
        self.told.push(Out::Event(event));
    }

    fn group(&mut self, frame: &eac3::Group<'_>) -> Result<()> {
        self.groups = self.groups.max(frame.index + 1);
        if matches!(self.stopped, Some(Ended::Rate(_))) {
            return Ok(());
        }
        let start = frame.offset;
        while self.damaged.pop_front_if(|at| *at < start).is_some() {}
        let core = &frame.core().header;
        let (acmod, lfeon, substreams) = (core.acmod, core.lfeon, frame.parts.len());
        let first = *self.first.get_or_insert((acmod, lfeon, substreams));
        // the decoder of the core forgets its overlap there, as at a change
        // of the sampling frequency; dependents that come or go leave it
        let core_changed = self
            .core
            .replace((acmod, lfeon))
            .is_some_and(|before| before != (acmod, lfeon));
        let damaged = self.damaged.front() == Some(&start)
            && (acmod, lfeon) == (first.0, first.1)
            && substreams != first.2;
        let (chans, pcm) = eac3::output_channels(frame, self.core_only);
        let rate_stop = RateStop::at(frame);
        let rate = rate_stop.map_or(frame.core().header.sample_rate, |stop| stop.to);
        let (old, old_rate) = if let Some(opened) = self.opened {
            opened
        } else {
            self.order = eac3::output_order(&chans, self.order_kind);
            let ordered: Vec<_> = self.order.iter().map(|&i| chans[i]).collect();
            let (mask, warning) = eac3::channel_mask(&ordered);
            if let Some(warning) = eac3::mask_warning(&ordered, warning, self.split, self.wave) {
                self.event(StreamEvent::Remark(warning));
            }
            let layout = Layout {
                channels: chans.len() as u16,
                mask,
                sample: WavSample::Float32,
            };
            self.opened = Some((layout, rate));
            self.channels.clone_from(&chans);
            self.event(StreamEvent::Opened {
                format: match frame.core().header.syntax {
                    oadec_eac3::Syntax::Ac3 => Format::Ac3,
                    oadec_eac3::Syntax::Eac3 => Format::Eac3,
                },
                layout,
                rate,
                names: ordered.iter().map(|c| c.name().to_string()).collect(),
                masks: ordered.iter().map(|c| c.wave_mask()).collect(),
                first_sample: 0,
            });
            (layout, rate)
        };
        // where the core alone is written, its channels are what may change
        let layout_changed = if self.core_only {
            chans != self.channels
        } else {
            frame.layout_changed
        };
        if self.policy == LayoutChange::Split {
            // each group has its own channels: a group whose channels differ
            // from the group before it begins the output anew, and so does
            // one of another sampling frequency
            if layout_changed || rate_stop.is_some() {
                if rate_stop.is_some() || core_changed {
                    self.delay.restart();
                }
                let what = match (rate_stop, chans != self.channels) {
                    (None, _) => "the channels of the programme",
                    (Some(_), false) => "the sampling frequency",
                    (Some(_), true) => "the channels of the programme and the sampling frequency",
                };
                self.order = eac3::output_order(&chans, self.order_kind);
                let ordered: Vec<_> = self.order.iter().map(|&i| chans[i]).collect();
                let (mask, warning) = eac3::channel_mask(&ordered);
                if let Some(warning) = eac3::mask_warning(&ordered, warning, self.split, self.wave)
                {
                    self.event(StreamEvent::Remark(warning));
                }
                let layout = Layout {
                    channels: chans.len() as u16,
                    mask,
                    sample: WavSample::Float32,
                };
                self.event(StreamEvent::ConfigChange {
                    unit: frame.index,
                    byte_offset: start,
                    what: what.to_string(),
                    policy: LayoutChange::Split,
                    old,
                    old_rate,
                    new: Some(layout),
                    new_rate: Some(rate),
                    new_names: ordered.iter().map(|c| c.name().to_string()).collect(),
                    new_masks: ordered.iter().map(|c| c.wave_mask()).collect(),
                    dropped_delay: self.delay.left(),
                });
                self.opened = Some((layout, rate));
                self.channels.clone_from(&chans);
            }
        } else if let Some(stop) = rate_stop {
            // no layout to keep holds two sampling frequencies
            if self.stopped.is_none() {
                self.event(StreamEvent::ConfigChange {
                    unit: frame.index,
                    byte_offset: start,
                    what: "the sampling frequency".to_string(),
                    policy: LayoutChange::Stop,
                    old,
                    old_rate,
                    new: None,
                    new_rate: Some(rate),
                    new_names: Vec::new(),
                    new_masks: Vec::new(),
                    dropped_delay: 0,
                });
                self.stopped = Some(Ended::Rate(stop));
            }
        } else {
            if layout_changed && !self.changed && !damaged {
                self.changed = true;
                let byte_offset = start;
                self.event(StreamEvent::ConfigChange {
                    unit: frame.index,
                    byte_offset,
                    what: "the channels of the programme".to_string(),
                    policy: self.policy,
                    old,
                    old_rate,
                    new: None,
                    new_rate: Some(rate),
                    new_names: Vec::new(),
                    new_masks: Vec::new(),
                    dropped_delay: 0,
                });
                if self.policy == LayoutChange::Stop && self.stopped.is_none() {
                    self.stopped = Some(Ended::Channels(frame.index, byte_offset));
                }
            } else if !layout_changed {
                self.changed = false;
            }
        }
        if self.stopped.is_some() {
            frame.end_output();
            return Ok(());
        }
        if chans != self.channels && self.silence.len() < frame.samples() {
            self.silence.resize(frame.samples(), 0.0);
        }
        let pcm = eac3::fit_channels(&self.channels, &chans, pcm, &self.silence);
        let mut bytes = Vec::new();
        eac3::interleave(&mut bytes, &pcm, &self.order, frame.samples());
        // the delay is over before the first place that is filled
        let mut silent = frame.leading_silence - self.delay.take(frame.leading_silence);
        let cut = self.delay.take(frame.samples() as u64);
        if cut > 0 {
            bytes.drain(..cut as usize * self.channels.len() * size_of::<f32>());
        }
        self.samples += silent + frame.samples() as u64 - cut;
        let channels = self.channels.len();
        let tail = eac3::tail(frame, self.core_only, &self.channels, &self.order);
        if let Some((tail, samples)) = tail {
            self.told.push(Out::Pcm(frame.index, tail, 0, channels));
            silent -= samples;
        }
        self.told
            .push(Out::Pcm(frame.index, bytes, silent, channels));
        Ok(())
    }
}

/// An AC-3 or E-AC-3 stream as it arrives.
///
/// Its frames are found once, by one splitter, and each is handed to every
/// lane; a lane is a programme with a pass of its own ([`Walk`]: its
/// decoders, dependent substreams, dither, overlap, look-ahead,
/// concealment, layout and counts), and the decoder of a programme takes
/// only the frames of its programme and counts the others, as the decode of
/// that programme alone does. A decode of one has one lane, of the
/// programme the options name; a decode of every programme has one for each
/// of the eight a stream can carry, which is opened at the first frame of
/// its programme and is dropped at the end if none came.
#[derive(Debug)]
struct Ac3 {
    splitter: Splitter,
    lanes: Vec<Ac3Lane>,
    /// Every programme is a member, and not the one the options name.
    every: bool,
    /// The silence `--fill-missing` may put into all of the programmes.
    budget: Budget,
    input_crc_failures: u64,
    /// The last independent substream, and where its syncframe began.
    core: (u8, u64),
}

/// One programme of an AC-3 family stream as it arrives.
#[derive(Debug)]
struct Ac3Lane {
    /// The programme: the substream id of its independent substream.
    id: u8,
    walk: Walk,
    groups: Groups,
    listed: Listed,
    /// Its first frame has come, and the sink has been told of it. Until
    /// then, what the lane has to say waits here.
    opened: bool,
    waiting: Vec<StreamEvent>,
    /// Its decode could not go on: nothing more of it is told.
    failed: Option<anyhow::Error>,
}

impl Ac3Lane {
    fn new(options: &StreamOptions, id: u8, programme: Option<u8>, opened: bool) -> Self {
        let pcm = &options.pcm;
        Self {
            id,
            walk: Walk::new(
                oadec_eac3::Options {
                    dither: pcm.dither,
                    tpnp: pcm.tpnp,
                    ecpl_full: pcm.ecpl_full,
                    block_info: false,
                    samples: true,
                },
                oadec_eac3::ProgramConfig {
                    programme,
                    layout: if options.on_layout_change == Some(LayoutChange::Split) {
                        oadec_eac3::LayoutPolicy::Follow
                    } else {
                        oadec_eac3::LayoutPolicy::Fixed
                    },
                    decorrelation: eac3::decorrelation(pcm.decorrelate),
                    aht_coupling_fill: pcm.aht_coupling_fill,
                },
                pcm.on_crc_error.unwrap_or_default(),
                Tally::<oadec_eac3::RuleId>::DEFAULT_MAX_PER_RULE,
            )
            .core_only(pcm.core_only)
            .limiting_silence(pcm.core_only)
            .fill_missing(pcm.fill_missing),
            groups: Groups {
                core_only: pcm.core_only,
                order_kind: pcm.order,
                policy: options.on_layout_change.unwrap_or(LayoutChange::Fixed),
                wave: options.wave,
                split: options.split,
                opened: None,
                order: Vec::new(),
                channels: Vec::new(),
                silence: Vec::new(),
                changed: false,
                first: None,
                core: None,
                damaged: VecDeque::new(),
                stopped: None,
                delay: eac3::Delay::new(pcm.drop_decoder_delay),
                samples: 0,
                groups: 0,
                told: Vec::new(),
            },
            listed: Listed::default(),
            opened,
            waiting: Vec::new(),
            failed: None,
        }
    }

    /// The programmes have one budget of silence between them, which the one
    /// that is decoding has.
    fn take_budget(&mut self, budget: &Budget) {
        if let Some(own) = self.walk.budget() {
            *own = *budget;
        }
    }

    fn give_budget(&mut self, budget: &mut Budget) {
        if let Some(own) = self.walk.budget() {
            *budget = *own;
        }
    }

    /// A syncframe at `offset`: what waited in the pass for it, then what
    /// it completes, told to `sink`.
    fn frame(
        &mut self,
        offset: u64,
        input: &FrameInput<'_>,
        sink: &mut dyn EverySink,
    ) -> Result<()> {
        // With the decorrelation on, the independent frame before this one
        // waited for it: what it lets go is told where it is, as it is with
        // the decorrelation off.
        if !self.opened
            && self.walk.header_for(input).is_some_and(|h| {
                h.stream_type != oadec_eac3::StreamType::Dependent && h.substream_id == self.id
            })
        {
            self.open(sink)?;
        }
        let groups = &mut self.groups;
        if let Some(at) = self
            .walk
            .settle(Some(input), &mut |frame| groups.group(frame))?
        {
            let found = self.listed.new_in(self.walk.diag(), self.groups.groups, at);
            self.tell(found, sink)?;
        }
        let groups = &mut self.groups;
        self.walk
            .frame_input(offset, input, &mut |frame| groups.group(frame))?;
        let found = self
            .listed
            .new_in(self.walk.diag(), self.groups.groups, offset);
        self.tell(found, sink)
    }

    /// Bytes at `offset` that are no syncframe.
    fn gap(
        &mut self,
        offset: u64,
        sync_error: bool,
        bytes: u64,
        sink: &mut dyn EverySink,
    ) -> Result<()> {
        self.walk.gap(offset, sync_error, bytes);
        let found = self
            .listed
            .new_in(self.walk.diag(), self.groups.groups, offset);
        self.tell(found, sink)
    }

    /// Tells `sink` the findings of a frame, then what its groups came to;
    /// before the lane is opened, they wait.
    fn tell(&mut self, found: Vec<Finding>, sink: &mut dyn EverySink) -> Result<()> {
        if !self.opened {
            // nothing but findings comes before the first frame of the
            // programme, which opens it
            self.waiting
                .extend(found.into_iter().map(StreamEvent::Finding));
            debug_assert!(self.groups.told.is_empty());
            return Ok(());
        }
        let id = self.id;
        for f in found {
            sink.event(id, &StreamEvent::Finding(f))?;
        }
        for out in self.groups.told.drain(..) {
            out.tell(id, sink)?;
        }
        Ok(())
    }

    /// Opens the lane in `sink`, and tells it what waited.
    fn open(&mut self, sink: &mut dyn EverySink) -> Result<()> {
        self.opened = true;
        sink.open(self.id)?;
        for event in std::mem::take(&mut self.waiting) {
            sink.event(self.id, &event)?;
        }
        Ok(())
    }

    /// The stream has ended: what waited in the pass is told, and the frame
    /// groups still held are taken.
    fn run_out(&mut self, sink: &mut dyn EverySink) -> Result<()> {
        let groups = &mut self.groups;
        if let Some(at) = self.walk.settle(None, &mut |frame| groups.group(frame))? {
            let found = self.listed.new_in(self.walk.diag(), self.groups.groups, at);
            self.tell(found, sink)?;
        }
        let groups = &mut self.groups;
        self.walk.run_out(&mut |frame| groups.group(frame))
    }

    /// The stream has ended, `pushed` bytes long: what the lane still holds
    /// is told, and its pass drawn up.
    fn finish(
        mut self,
        options: &StreamOptions,
        budget: &mut Budget,
        splitter: &Splitter,
        pushed: u64,
        sink: &mut dyn EverySink,
        elapsed: f64,
    ) -> Result<StreamEnd> {
        self.take_budget(budget);
        let ended = self.run_out(sink);
        // the programmes behind one that fails have what it left
        self.give_budget(budget);
        ended?;
        let Self {
            walk,
            mut groups,
            mut listed,
            id,
            ..
        } = self;
        let named = walk.config().programme;
        let pass = walk.draw_up(splitter.sync_errors, splitter.skipped);
        eac3::programme_carried(&pass.0, named)?;
        let found = listed.new_in(pass.0.diag(), groups.groups, pushed);
        for f in found {
            sink.event(id, &StreamEvent::Finding(f))?;
        }
        for out in groups.told.drain(..) {
            out.tell(id, sink)?;
        }
        let Some(mut report) = eac3::Report::delivered(&options.name, pass, elapsed) else {
            return Err(crate::info::no_stream_named(&options.name));
        };
        report.dropped_delay = groups.delay.dropped;
        report.written = groups.samples;
        let mut unlisted = Vec::new();
        crate::verify::visit_unlisted(report.diagnostics(), |kind, count| {
            unlisted.push((kind, count));
        });
        Ok(StreamEnd {
            format: match report.syntax() {
                Some(oadec_eac3::Syntax::Ac3) => Format::Ac3,
                _ => Format::Eac3,
            },
            findings: report.findings(),
            samples: groups.samples,
            units: groups.groups,
            bytes: pushed,
            queue: QueueStats::default(),
            unlisted,
            told: Told::Ac3 {
                report: Box::new(report),
                stopped: groups.stopped,
            },
        })
    }
}

impl Ac3 {
    fn new(options: &StreamOptions, every: bool) -> Self {
        let lanes = if every {
            (0..8)
                .map(|id| Ac3Lane::new(options, id, Some(id), false))
                .collect()
        } else {
            let programme = options.pcm.programme;
            vec![Ac3Lane::new(
                options,
                programme.unwrap_or(0),
                programme,
                true,
            )]
        };
        Self {
            splitter: Splitter::new(eac3::READ_BYTES).concealing(
                options.pcm.on_crc_error.unwrap_or_default() == oadec_eac3::OnCrcError::Conceal,
            ),
            lanes,
            every,
            budget: Budget::default(),
            input_crc_failures: 0,
            core: (0, 0),
        }
    }

    fn push(
        &mut self,
        bytes: &[u8],
        walking: &mut Walking,
        sink: &mut dyn EverySink,
    ) -> Result<()> {
        self.splitter.push(bytes);
        self.split(walking, sink)
    }

    /// A lane could not go on: in a decode of one that is the end of the
    /// decode, and in a decode of every programme the end of that one's.
    fn fail(every: bool, lane: &mut Ac3Lane, e: anyhow::Error) -> Result<()> {
        if !every {
            return Err(e);
        }
        lane.failed = Some(e);
        Ok(())
    }

    /// Notes the group of the syncframe at `offset`, which has damage behind
    /// it or in its own header if `damaged`, for the lane of its programme.
    /// It is one of the group at `core`, or begins one.
    fn group_of(
        core: &mut (u8, u64),
        lanes: &mut [Ac3Lane],
        offset: u64,
        header: &oadec_eac3::FrameHeader,
        damaged: bool,
    ) {
        if header.stream_type != oadec_eac3::StreamType::Dependent {
            *core = (header.substream_id, offset);
        }
        let (id, start) = *core;
        for lane in lanes {
            // a lane that has failed takes no group any more
            if lane.failed.is_some() || !damaged || lane.id != id {
                continue;
            }
            let groups = &mut lane.groups;
            if groups.policy == LayoutChange::Stop && groups.damaged.back() != Some(&start) {
                groups.damaged.push_back(start);
            }
        }
    }

    /// Hands a syncframe to every lane.
    fn frame(
        every: bool,
        lanes: &mut [Ac3Lane],
        budget: &mut Budget,
        input: &FrameInput<'_>,
        sink: &mut dyn EverySink,
    ) -> Result<()> {
        for lane in lanes.iter_mut().filter(|lane| lane.failed.is_none()) {
            lane.take_budget(budget);
            let taken = lane.frame(input.offset(), input, sink);
            lane.give_budget(budget);
            if let Err(e) = taken {
                Self::fail(every, lane, e)?;
            }
        }
        Ok(())
    }

    /// Takes whatever the splitter can tell, and tells `sink`.
    fn split(&mut self, walking: &mut Walking, sink: &mut dyn EverySink) -> Result<()> {
        loop {
            match self.splitter.next() {
                Split::Wait | Split::End => return Ok(()),
                Split::Gap {
                    offset,
                    sync_error,
                    bytes,
                } => {
                    for lane in &mut self.lanes {
                        if lane.failed.is_some() {
                            continue;
                        }
                        if let Err(e) = lane.gap(offset, sync_error, bytes, sink) {
                            Self::fail(self.every, lane, e)?;
                        }
                    }
                }
                Split::Frame {
                    offset,
                    bytes,
                    header,
                    crc,
                    followed,
                } => {
                    walking.at(offset);
                    Self::group_of(&mut self.core, &mut self.lanes, offset, &header, !followed);
                    let input = FrameInput::new(bytes, &header).at(offset).with_crc(crc);
                    if self.every && self.lanes[0].walk.conceals_crc(&input) {
                        self.input_crc_failures += 1;
                    }
                    let (lanes, budget) = (&mut self.lanes, &mut self.budget);
                    Self::frame(self.every, lanes, budget, &input, sink)?;
                }
                Split::Lost(lost) => {
                    walking.at(lost.offset);
                    let header = &lost.header;
                    Self::group_of(&mut self.core, &mut self.lanes, lost.offset, header, true);
                    let (lanes, budget) = (&mut self.lanes, &mut self.budget);
                    Self::frame(self.every, lanes, budget, &lost.input(), sink)?;
                }
            }
        }
    }

    fn finish(
        mut self,
        options: &StreamOptions,
        pushed: u64,
        sink: &mut dyn EverySink,
        elapsed: impl Fn() -> f64,
    ) -> Result<FinishedMembers> {
        self.splitter.finish();
        let mut nobody = Walking::of(None, "reading", 0);
        self.split(&mut nobody, sink)?;
        let Self {
            splitter,
            lanes,
            every,
            mut budget,
            input_crc_failures: input_crc,
            ..
        } = self;
        let elapsed = elapsed();
        let mut members = Vec::new();
        for lane in lanes {
            // a programme the stream never carried is no member
            if !lane.opened {
                continue;
            }
            let id = lane.id;
            let samples = lane.groups.samples;
            if let Some(error) = lane.failed {
                members.push((id, MemberEnd::Failed { error, samples }));
                continue;
            }
            match lane.finish(options, &mut budget, &splitter, pushed, sink, elapsed) {
                Ok(end) => members.push((id, MemberEnd::Ended(Box::new(end)))),
                Err(e) if every => members.push((id, MemberEnd::Failed { error: e, samples })),
                Err(e) => return Err(e),
            }
        }
        if members.is_empty() {
            if input_crc > 0 {
                let error = crate::calls::no_stream(format!(
                    "could not identify any programme in {}",
                    options.name
                ));
                return Err(eac3::unidentified_crc(error, input_crc));
            }
            return Err(crate::info::no_stream_named(&options.name));
        }
        let format = members
            .iter()
            .find_map(|(_, m)| match m {
                MemberEnd::Ended(end) => Some(end.format),
                MemberEnd::Failed { .. } => None,
            })
            .unwrap_or(Format::Eac3);
        let reported_crc: u64 = members
            .iter()
            .filter_map(|(_, member)| match member {
                MemberEnd::Ended(end) => Some(end.crc_concealed_syncframes()),
                MemberEnd::Failed { .. } => None,
            })
            .sum();
        Ok(FinishedMembers {
            format,
            members,
            unassigned_crc_syncframes: input_crc.saturating_sub(reported_crc),
        })
    }
}

/// Reads `from` to its end on a thread of its own and decodes what it reads
/// into `sink`, with a queue of at most [`QUEUE_PIECES`] pieces between the
/// two. The reader is read once, and a decode that reaches the end of the
/// stream takes all that is read.
///
/// When the decode ends early, it closes the queue and asks the reader to
/// stop. A read already in progress can outlive the decode until it returns;
/// what it reads is lost to the caller.
///
/// # Errors
/// What reading gives, including a panic of the reader, and what
/// [`StreamDecoder::push`] and [`StreamDecoder::finish`] give.
pub fn decode_reader(
    from: Box<dyn Read + Send>,
    options: StreamOptions,
    sink: &mut dyn StreamSink,
) -> Result<StreamEnd> {
    let (decoder, high_water, read) =
        read_through(from, StreamDecoder::new(options), &mut One(&mut *sink))?;
    let mut end = decoder.finish(&mut *sink)?;
    sink.flush()?;
    end.queue.bound = QUEUE_PIECES;
    end.queue.high_water = high_water;
    debug_assert_eq!(end.bytes, read);
    Ok(end)
}

/// Owns the reader and the receiving end of its queue. Closing the queue
/// wakes a reader waiting to send. A reader still in a read stops when that
/// read returns.
struct ReadQueue {
    pieces: Option<Receiver<io::Result<Vec<u8>>>>,
    reader: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Drop for ReadQueue {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.pieces.take());
        if let Some(reader) = self.reader.take().filter(JoinHandle::is_finished) {
            let _ = reader.join();
        }
    }
}

/// Reads `from` to its end on a thread of its own, as [`decode_reader`]
/// does, and pushes what it reads to `decoder`, which tells `sink`: the
/// decoder, the most pieces the queue held at once, and the bytes read.
fn read_through(
    from: Box<dyn Read + Send>,
    mut decoder: StreamDecoder,
    sink: &mut dyn EverySink,
) -> Result<(StreamDecoder, usize, u64)> {
    let name = decoder.options.name.clone();
    let (to, pieces) = mpsc::sync_channel::<io::Result<Vec<u8>>>(QUEUE_PIECES);
    let sent = Arc::new(AtomicUsize::new(0));
    let read = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (sent, read) = (Arc::clone(&sent), Arc::clone(&read));
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            // Disconnect after dropping the reader, so a consumer that
            // reaches disconnection can join without waiting for user code.
            let sender = to;
            let mut from = from;
            while !stop.load(Ordering::Relaxed) {
                let mut piece = vec![0u8; PIECE];
                let n = match from.read(&mut piece) {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = sender.send(Err(e));
                        return;
                    }
                };
                piece.truncate(n);
                read.fetch_add(n as u64, Ordering::Relaxed);
                if sender.send(Ok(piece)).is_err() {
                    return;
                }
                sent.fetch_add(1, Ordering::Release);
            }
        })
    };
    let mut queue = ReadQueue {
        pieces: Some(pieces),
        reader: Some(reader),
        stop,
    };
    let pieces = queue.pieces.as_ref().expect("the reader queue");
    // A decode on threads has what it holds decoded here alone when it is
    // flushed, so it does not take a writer that is a little slower than it
    // for one that has nothing more to give yet.
    let patience = match decoder.options.pcm.threads {
        Some(2..) => PATIENCE,
        _ => Duration::ZERO,
    };
    let mut received = 0usize;
    let mut high_water = 0usize;
    loop {
        // what the queue holds as the decode comes to it
        let held = sent.load(Ordering::Acquire).saturating_sub(received);
        high_water = high_water.max(held);
        let next = match pieces.try_recv() {
            Err(TryRecvError::Empty) if !patience.is_zero() => {
                pieces.recv_timeout(patience).map_err(|e| match e {
                    RecvTimeoutError::Timeout => TryRecvError::Empty,
                    RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
                })
            }
            next => next,
        };
        let piece = match next {
            Ok(piece) => piece,
            Err(TryRecvError::Empty) => {
                decoder.flush_to(sink)?;
                sink.flush()?;
                match pieces.recv() {
                    Ok(piece) => piece,
                    Err(_) => break,
                }
            }
            Err(TryRecvError::Disconnected) => break,
        };
        received += 1;
        if piece.is_err() {
            // what was read before the error is told before it is given,
            // however far the decode and the checks were behind
            decoder.flush_to(sink)?;
            sink.flush()?;
        }
        let piece = piece.with_context(|| format!("reading {name}"))?;
        decoder.push_to(&piece, sink)?;
    }
    let reader = queue.reader.take().expect("the reader owns its queue");
    if let Err(panic) = reader.join() {
        decoder.flush_to(sink)?;
        sink.flush()?;
        let message = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        anyhow::bail!("reading {name}: reader panicked: {message}");
    }
    Ok((decoder, high_water, read.load(Ordering::Relaxed)))
}

/// Bytes of the WAVE header a stream of integers to standard output begins
/// with. A stream of floats has a `fact` chunk too, [`decode::WAV_FACT_LEN`]
/// more: its header is not this long, and its samples do not begin here.
pub const STREAM_WAVE_HEADER_LEN: usize = 12 + 8 + 40 + 8;

/// What the `RIFF` size and the `data` size of a WAVE stream hold: the
/// length is not known when the header goes out, and nothing goes back to
/// it.
pub const UNKNOWN_LENGTH: u32 = 0xFFFF_FFFF;

/// The header of a WAVE stream of samples shaped as `spec`: `RIFF`/`WAVE`, an
/// extensible `fmt ` chunk as a WAVE file of the decode has, for floats a
/// `fact` chunk whose count is [`UNKNOWN_LENGTH`] too, and a `data` chunk,
/// both sizes [`UNKNOWN_LENGTH`]. There is no `JUNK` chunk to become
/// `ds64` and no RF64: a stream is never gone back over. See
/// `docs/streaming.md` for what receivers make of it.
#[must_use]
pub fn stream_wave_header(spec: WavSpec) -> Vec<u8> {
    let mut out = Vec::with_capacity(STREAM_WAVE_HEADER_LEN);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&UNKNOWN_LENGTH.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(&decode::wave_fmt_chunk(spec));
    if spec.sample.is_float() {
        out.extend_from_slice(&decode::wave_fact_chunk(u64::from(UNKNOWN_LENGTH)));
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&UNKNOWN_LENGTH.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Every programme, or every presentation, of one stream in one pass.
// ---------------------------------------------------------------------------

/// What a decode of every member of a stream decodes: the programmes of an
/// AC-3 family stream (`decode --programme all`), or the presentations of a
/// TrueHD stream (`decode -p all` with `--json` or `--report`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    /// Every programme an AC-3 or E-AC-3 stream carries, by the substream id
    /// of its independent substream (clause E.2.8.3). A TrueHD stream
    /// refuses it ([`EVERY_PROGRAMME_IS_AC3`]).
    Programmes,
    /// Every presentation a TrueHD or MLP stream carries itself: a
    /// presentation that is a copy of another is that one, and is not a
    /// member. An AC-3 family stream refuses it
    /// ([`PRESENTATION_IS_TRUEHD`]).
    Presentations,
}

/// The refusal of `--programme all` for a stream that has presentations.
pub const EVERY_PROGRAMME_IS_AC3: &str = "--programme all decodes every programme of an AC-3 or \
     E-AC-3 stream; a TrueHD stream has presentations: ask for -p all";

/// Where a decode of every member writes what it makes: what a
/// [`StreamSink`] is told, told for one member at a time.
///
/// A member is opened before anything of it is told, and the members are
/// opened in the order the stream first carries them, which need not be the
/// order of their ids. The events and samples of one member come in the
/// order a decode of that member alone tells them ([`StreamSink`]); those of
/// different members interleave as their units do in the stream.
pub trait EverySink {
    /// Member `id` is met for the first time.
    ///
    /// # Errors
    /// Whatever the sink cannot make for it. An error here ends the decode
    /// of member `id` alone ([`MemberEnd::Failed`]): nothing of it is told
    /// after.
    fn open(&mut self, id: u8) -> Result<()>;

    /// Something the decode of member `id` has to say.
    ///
    /// # Errors
    /// Whatever the sink cannot do with it. An error here ends the decode
    /// of member `id` alone ([`MemberEnd::Failed`]).
    fn event(&mut self, id: u8, event: &StreamEvent) -> Result<()>;

    /// The samples of a unit of member `id`.
    ///
    /// # Errors
    /// As [`Self::event`].
    fn pcm(&mut self, id: u8, frame: PcmFrame<'_>) -> Result<()>;

    /// As [`StreamSink::flush`], for every member at once.
    ///
    /// # Errors
    /// Whatever the sink cannot do; the decode ends with it.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// What the decode of one member came to.
#[derive(Debug)]
pub enum MemberEnd {
    /// It decoded to the end of the stream: what a decode of it alone
    /// ([`decode_reader`] with [`PcmOptions::programme`] or
    /// [`PcmOptions::presentation`] naming it) comes to, but for the queue,
    /// which is the pass's ([`EveryEnd::queue`]), and its elapsed time.
    Ended(Box<StreamEnd>),
    /// It could not go on: what a decode of it alone ends with an error at
    /// (exit 2). Nothing more of it was told after the error; what was told
    /// before it stays told. The other members are decoded on.
    Failed {
        /// Why.
        error: anyhow::Error,
        /// Samples of it told before the error, per channel.
        samples: u64,
    },
}

impl MemberEnd {
    /// The exit code a decode of this member alone ends with: 0, 4 or 7 by
    /// its verdict, 2 where it failed.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Ended(end) => end.verdict().exit_code(),
            Self::Failed { .. } => 2,
        }
    }
}

/// What a decode of every member came to.
#[derive(Debug)]
pub struct EveryEnd {
    /// The syntax of the stream.
    pub format: Format,
    /// Each member, by its id in ascending order.
    pub members: Vec<(u8, MemberEnd)>,
    /// E-AC-3 CRC failures absent from the individual programme reports.
    pub unassigned_crc_syncframes: u64,
    /// Bytes of the stream read, once each.
    pub bytes: u64,
    /// How the queue between the reader and the decode was used.
    pub queue: QueueStats,
}

struct FinishedMembers {
    format: Format,
    members: Vec<(u8, MemberEnd)>,
    unassigned_crc_syncframes: u64,
}

/// Reads `from` once, to its end, on a thread of its own, as
/// [`decode_reader`] does, and decodes every member `every` names into
/// `sink`, each as a decode of it alone would.
///
/// The bytes are framed once and each unit is routed once: for an AC-3
/// family stream a frame goes to the programme of the independent frame it
/// is or follows, and each programme has a decoder of its own (dependent
/// substreams, dither, overlap, look-ahead, concealment, layout and
/// counts); for a TrueHD stream one [`oadec_truehd::MultiDecoder`] decodes
/// every presentation and the checks of `verify` run once, beside it. What
/// is held is bounded by the members and not by the length of the stream.
///
/// # Errors
/// What reading gives, including a panic of the reader; a stream that holds no member, said as a decode of
/// one says it ([`crate::Error::NoStream`]); an option that does not apply
/// to the codec, in the words a decode of one refuses it in, and
/// [`EVERY_PROGRAMME_IS_AC3`] or [`PRESENTATION_IS_TRUEHD`] where `every`
/// does not; and what [`EverySink::flush`] gives. An error of one member's
/// decode, or of the sink of one member, is that member's
/// ([`MemberEnd::Failed`]).
pub fn decode_reader_every(
    from: Box<dyn Read + Send>,
    options: StreamOptions,
    every: Every,
    sink: &mut dyn EverySink,
) -> Result<EveryEnd> {
    let (decoder, high_water, read) =
        read_through(from, StreamDecoder::of_every(options, every), sink)?;
    let FinishedMembers {
        format,
        mut members,
        unassigned_crc_syncframes,
    } = decoder.finish_members(sink)?;
    sink.flush()?;
    let mut queue = QueueStats {
        bound: QUEUE_PIECES,
        high_water,
        ..QueueStats::default()
    };
    for (_, member) in &mut members {
        if let MemberEnd::Ended(end) = member {
            end.queue.bound = QUEUE_PIECES;
            end.queue.high_water = high_water;
            queue.units_bound = end.queue.units_bound;
            queue.units_high_water = end.queue.units_high_water;
            debug_assert_eq!(end.bytes, read);
        }
    }
    Ok(EveryEnd {
        format,
        members,
        unassigned_crc_syncframes,
        bytes: read,
        queue,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r14_p1_reader_panic_is_an_error_for_one_and_every_presentation() {
        use std::io::Cursor;

        struct PanicsAtEnd(Cursor<&'static [u8]>);

        impl Read for PanicsAtEnd {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(bytes)?;
                assert_ne!(n, 0, "the test reader panicked");
                Ok(n)
            }
        }

        let source = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.mlp");
        for threads in [1, 4] {
            let mut options = StreamOptions::new("panicking reader");
            options.pcm.threads = Some(threads);
            let mut sink = InOrder::default();
            let read = || Box::new(PanicsAtEnd(Cursor::new(&source[..source.len() / 2])));
            let error = decode_reader(read(), options.clone(), &mut sink)
                .expect_err("partial audio is not a successful decode");
            assert!(format!("{error:#}").contains("the test reader panicked"));
            let error = decode_reader_every(
                read(),
                options,
                Every::Presentations,
                &mut Members::default(),
            )
            .expect_err("partial members are not a successful decode");
            assert!(format!("{error:#}").contains("the test reader panicked"));
        }
    }

    #[test]
    fn a_failed_sink_returns_while_the_reader_is_blocked() {
        struct BlockedRead {
            reading: SyncSender<()>,
            gate: Receiver<()>,
            ended: SyncSender<()>,
        }

        impl Read for BlockedRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                self.reading.send(()).unwrap();
                self.gate.recv().unwrap();
                Ok(0)
            }
        }

        impl Drop for BlockedRead {
            fn drop(&mut self) {
                let _ = self.ended.send(());
            }
        }

        struct FailedSink {
            reading: Receiver<()>,
            panics: bool,
        }

        impl StreamSink for FailedSink {
            fn event(&mut self, _: &StreamEvent) -> Result<()> {
                Ok(())
            }

            fn pcm(&mut self, _: PcmFrame<'_>) -> Result<()> {
                Ok(())
            }

            fn flush(&mut self) -> Result<()> {
                self.reading.recv().unwrap();
                assert!(!self.panics, "the sink panicked");
                anyhow::bail!("the sink failed")
            }
        }

        let limit = Duration::from_secs(60);
        for panics in [false, true] {
            let (reading, in_read) = mpsc::sync_channel(0);
            let (open, gate) = mpsc::sync_channel(1);
            let (ended, end) = mpsc::sync_channel(1);
            let (returned, result) = mpsc::sync_channel(1);
            let decode = std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    decode_reader(
                        Box::new(BlockedRead {
                            reading,
                            gate,
                            ended,
                        }),
                        StreamOptions::new("reader"),
                        &mut FailedSink {
                            reading: in_read,
                            panics,
                        },
                    )
                });
                returned.send(result).unwrap();
            });
            let result = result.recv_timeout(limit);
            // Let even a reader waited for by mistake finish before asserting.
            open.send(()).unwrap();
            end.recv_timeout(limit).unwrap();
            decode.join().unwrap();
            let result = result.expect("the decode waited for its blocked reader");
            if panics {
                assert_eq!(
                    *result.unwrap_err().downcast::<&str>().unwrap(),
                    "the sink panicked"
                );
            } else {
                assert_eq!(result.unwrap().unwrap_err().to_string(), "the sink failed");
            }
        }
    }

    /// A TrueHD stream of 2 400 access units, with four bytes changed.
    fn damaged_truehd() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.mlp"
        );
        let mut bytes = std::fs::read(path).expect("the fixture");
        for at in [10_000, 100_000, 200_000, 300_000] {
            bytes[at] ^= 0x41;
        }
        bytes
    }

    /// What a sink was told, in one list.
    #[derive(Debug, Default)]
    struct InOrder(Vec<Told>);

    #[derive(Debug, PartialEq)]
    enum Told {
        Finding(Finding),
        Pcm(u64),
    }

    impl StreamSink for InOrder {
        fn event(&mut self, event: &StreamEvent) -> Result<()> {
            if let StreamEvent::Finding(f) = event {
                self.0.push(Told::Finding(f.clone()));
            }
            Ok(())
        }

        fn pcm(&mut self, frame: PcmFrame<'_>) -> Result<()> {
            self.0.push(Told::Pcm(frame.unit));
            Ok(())
        }
    }

    /// The findings the checks make at each access unit of `bytes`, by the
    /// unit they are made at, from a scan of the units outside the decode.
    fn made_at(bytes: &[u8]) -> Vec<Vec<Finding>> {
        let mut extractor = Extractor::new();
        extractor.push(bytes);
        let mut units = Vec::new();
        while let Some(unit) = extractor.next_unit().expect("framed") {
            units.push(unit);
        }
        units.extend(extractor.finish().expect("framed").0);
        let mut scan = Scan::named("", oadec_truehd::Tally::DEFAULT_MAX_PER_RULE);
        let (mut since, mut listed) = (0, Listed::default());
        units
            .iter()
            .map(|unit| {
                let index = scan.units;
                scan.take_unit(unit, &mut since);
                listed.new_in(&scan.diag.tally, index, unit.offset)
            })
            .collect()
    }

    /// The findings the checks make at a unit are told before the samples of
    /// that unit and after the samples of the units before it. A finding
    /// says which unit it is about, which can be the unit before the one it
    /// was made at, so the unit it was made at is taken from a scan of the
    /// same units outside the decode.
    #[test]
    fn the_findings_made_at_a_unit_are_told_before_its_samples() {
        let bytes = damaged_truehd();
        let made = made_at(&bytes);
        let expected: Vec<(u64, &Finding)> = made
            .iter()
            .enumerate()
            .flat_map(|(k, found)| found.iter().map(move |f| (k as u64, f)))
            .collect();
        assert!(expected.len() > 4, "damage is found");
        let mut told = InOrder::default();
        let mut decoder = StreamDecoder::new(StreamOptions::new("<stdin>"));
        for piece in bytes.chunks(70_000) {
            decoder.push(piece, &mut told).expect("pushed");
        }
        decoder.finish(&mut told).expect("decoded");
        let (mut next, mut last_pcm) = (0, None::<u64>);
        for event in &told.0 {
            match event {
                Told::Finding(f) if next < expected.len() => {
                    let (at, made) = expected[next];
                    assert_eq!(f, made, "the findings are the checks' own, in order");
                    assert!(
                        last_pcm.is_none_or(|u| u < at),
                        "a finding made at unit {at} after the samples of unit {last_pcm:?}"
                    );
                    next += 1;
                }
                // what the end of the stream adds, after every unit
                Told::Finding(_) => {}
                Told::Pcm(unit) => {
                    assert!(
                        expected.get(next).is_none_or(|&(at, _)| at > *unit),
                        "the samples of unit {unit} before a finding made at it"
                    );
                    last_pcm = Some(*unit);
                }
            }
        }
        assert_eq!(next, expected.len(), "every finding was told");
    }

    /// Opens its gate when it goes: a test that fails does not leave the
    /// decode it holds waiting for checks that never come.
    struct Opens(Arc<Gate>);

    impl Drop for Opens {
        fn drop(&mut self) {
            self.0.tell(|state| state.open = true);
        }
    }

    impl Gate {
        /// What it has been told, once `until` holds of it.
        fn until(&self, until: impl Fn(&GateState) -> bool) -> GateState {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !until(&state) {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            *state
        }
    }

    /// Checks that do not keep up hold the decode back. Held until the test
    /// lets them go, they leave the decode stopped with as many units
    /// waiting for them as the bound, not one more, and the stream not
    /// ended; let go, they see the stream to its end with never more units
    /// waiting. Nothing here waits on a clock: the test waits until the
    /// decode says it waits, or has more units waiting than the bound.
    #[test]
    fn slow_checks_hold_the_decode_to_its_bound() {
        let bytes = damaged_truehd();
        let bound = UNITS_AHEAD + 1;
        let gate = Arc::new(Gate::default());
        let opens = Opens(Arc::clone(&gate));
        let held_with = Arc::clone(&gate);
        // made on the thread it runs on: a decode is not sent between threads
        let decode = std::thread::spawn(move || {
            let mut decoder =
                StreamDecoder::new(StreamOptions::new("<stdin>")).with_held_checks(held_with);
            let mut told = InOrder::default();
            for piece in bytes.chunks(64 << 10) {
                decoder.push(piece, &mut told)?;
            }
            let end = decoder.finish(&mut told)?;
            anyhow::Ok((end, told))
        });
        // the decode goes as far as it may while the checks take nothing
        let held = gate.until(|state| state.held || state.most > bound);
        assert!(
            held.most <= bound,
            "{} units waited for checks that took none: the bound is {bound}",
            held.most
        );
        assert_eq!(held.waiting, bound, "{held:?}");
        assert_eq!(held.decoded, bound as u64, "{held:?}");
        assert!(
            !decode.is_finished(),
            "the decode went on without its checks"
        );
        drop(opens);
        let (end, told) = decode
            .join()
            .expect("the decode did not panic")
            .expect("decoded");
        assert_eq!(end.queue.units_bound, bound);
        assert_eq!(end.queue.units_high_water, bound, "{:?}", end.queue);
        assert!(gate.until(|_| true).most <= bound);
        assert_eq!(end.units, 2400);
        let samples = told.0.iter().filter(|t| matches!(t, Told::Pcm(_))).count();
        assert!(samples > bound, "the rest of the stream was told");
    }

    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
    }

    fn le16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().expect("two bytes"))
    }

    #[test]
    fn a_wave_stream_says_its_length_is_unknown_and_its_samples_are_as_a_file_has_them() {
        for (spec, bits, subformat) in [
            (
                WavSpec {
                    channels: 8,
                    rate: 48_000,
                    mask: 0x63F,
                    sample: WavSample::Int24,
                },
                24u16,
                1u8,
            ),
            (
                WavSpec {
                    channels: 2,
                    rate: 44_100,
                    mask: 0x3,
                    sample: WavSample::Float32,
                },
                32,
                3,
            ),
        ] {
            let header = stream_wave_header(spec);
            let fact = if spec.sample.is_float() { 12 } else { 0 };
            assert_eq!(header.len(), STREAM_WAVE_HEADER_LEN + fact);
            assert_eq!(&header[0..4], b"RIFF");
            assert_eq!(le32(&header, 4), UNKNOWN_LENGTH);
            assert_eq!(&header[8..12], b"WAVE");
            assert_eq!(&header[12..16], b"fmt ");
            assert_eq!(le32(&header, 16), 40);
            assert_eq!(le16(&header, 20), 0xFFFE);
            assert_eq!(le16(&header, 22), spec.channels);
            assert_eq!(le32(&header, 24), spec.rate);
            let align = spec.channels * bits / 8;
            assert_eq!(le32(&header, 28), spec.rate * u32::from(align));
            assert_eq!(le16(&header, 32), align);
            assert_eq!(le16(&header, 34), bits);
            assert_eq!(le16(&header, 36), 22);
            assert_eq!(le16(&header, 38), bits);
            assert_eq!(le32(&header, 40), spec.mask);
            assert_eq!(header[44], subformat);
            if fact > 0 {
                assert_eq!(&header[60..64], b"fact");
                assert_eq!(le32(&header, 64), 4);
                assert_eq!(le32(&header, 68), UNKNOWN_LENGTH);
            }
            assert_eq!(&header[60 + fact..64 + fact], b"data");
            assert_eq!(le32(&header, 64 + fact), UNKNOWN_LENGTH);
        }
    }

    #[test]
    fn the_shape_of_a_sample_is_its_channels_times_their_width() {
        let int = Layout {
            channels: 6,
            mask: 0x3F,
            sample: WavSample::Int24,
        };
        let float = Layout {
            sample: WavSample::Float32,
            ..int
        };
        assert_eq!(int.frame_bytes(), 18);
        assert_eq!(float.frame_bytes(), 24);
    }

    /// A reader that counts the bytes it hands out and the reads asked of it
    /// after it said the end.
    #[derive(Debug)]
    struct Counted {
        bytes: io::Cursor<Vec<u8>>,
        read: Arc<AtomicU64>,
        past_end: Arc<AtomicU64>,
        ended: bool,
    }

    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.ended {
                self.past_end.fetch_add(1, Ordering::Relaxed);
            }
            let n = self.bytes.read(buf)?;
            self.ended |= n == 0;
            self.read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    /// The frame groups of an E-AC-3 fixture, each independent frame
    /// renumbered as programme `id`, its CRCs put right.
    fn eac3_groups(name: &str, id: u8) -> Vec<Vec<u8>> {
        let path = format!(
            "{}/../oadec-eac3/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let stream = std::fs::read(path).expect("the fixture");
        let mut groups: Vec<Vec<u8>> = Vec::new();
        let mut at = 0;
        while at < stream.len() {
            let header = oadec_eac3::FrameHeader::parse(&stream[at..]).expect("whole frames");
            let mut frame = stream[at..at + header.frame_bytes].to_vec();
            if header.stream_type == oadec_eac3::StreamType::Dependent {
                groups.last_mut().expect("a group").extend(frame);
            } else {
                frame[2] = (frame[2] & !0x38) | (id << 3);
                oadec_eac3::repair::fix_crcs(&mut frame).expect("a whole syncframe");
                groups.push(frame);
            }
            at += header.frame_bytes;
        }
        groups
    }

    /// Programme 0 in stereo and programme 1 in 7.1 (an independent and a
    /// dependent substream), interleaved group by group.
    fn two_programmes() -> Vec<u8> {
        let zero = eac3_groups("eac3-20-coupled.ec3", 0);
        let one = eac3_groups("eac3-71-tones.ec3", 1);
        let mut out = Vec::new();
        for i in 0..zero.len().max(one.len()) {
            out.extend(zero.get(i).into_iter().flatten());
            out.extend(one.get(i).into_iter().flatten());
        }
        out
    }

    /// The groups with damage in them are noted for the programme they are
    /// of, once each, and only where a change of the layout ends the stream:
    /// a lane that takes no group off its list gets none on it, and one that
    /// has failed takes none.
    #[test]
    fn damaged_groups_are_noted_for_their_programme_alone() {
        let stream = two_programmes();
        for (policy, fails, noted) in [
            (Some(LayoutChange::Stop), false, true),
            (Some(LayoutChange::Stop), true, false),
            (Some(LayoutChange::Fixed), false, false),
            (Some(LayoutChange::Split), false, false),
            (None, false, false),
        ] {
            let options = StreamOptions {
                on_layout_change: policy,
                ..StreamOptions::new("two programmes")
            };
            let mut ac3 = Ac3::new(&options, true);
            if fails {
                for lane in &mut ac3.lanes {
                    lane.failed = Some(anyhow::anyhow!("the sink"));
                }
            }
            let mut starts = Vec::new();
            let mut at = 0;
            while at < stream.len() {
                let header = oadec_eac3::FrameHeader::parse(&stream[at..]).expect("whole frames");
                let offset = at as u64;
                if header.stream_type != oadec_eac3::StreamType::Dependent {
                    starts.push((header.substream_id, offset));
                }
                let damaged = header.substream_id == 1
                    || header.stream_type == oadec_eac3::StreamType::Dependent;
                Ac3::group_of(&mut ac3.core, &mut ac3.lanes, offset, &header, damaged);
                at += header.frame_bytes;
            }
            for lane in &ac3.lanes {
                let expected: Vec<u64> = starts
                    .iter()
                    .filter(|(id, _)| noted && lane.id == 1 && *id == 1)
                    .map(|(_, start)| *start)
                    .collect();
                assert_eq!(
                    lane.groups.damaged, expected,
                    "{policy:?}, failed {fails}, programme {}",
                    lane.id
                );
            }
        }
    }

    /// The samples a sink was told, member by member.
    #[derive(Debug, Default)]
    struct Members {
        opened: Vec<u8>,
        pcm: BTreeMap<u8, Vec<u8>>,
    }

    impl EverySink for Members {
        fn open(&mut self, id: u8) -> Result<()> {
            self.opened.push(id);
            Ok(())
        }

        fn event(&mut self, _: u8, _: &StreamEvent) -> Result<()> {
            Ok(())
        }

        fn pcm(&mut self, id: u8, frame: PcmFrame<'_>) -> Result<()> {
            self.pcm
                .entry(id)
                .or_default()
                .extend_from_slice(frame.bytes);
            Ok(())
        }
    }

    /// The samples of one sink.
    #[derive(Debug, Default)]
    struct Samples(Vec<u8>);

    impl StreamSink for Samples {
        fn event(&mut self, _: &StreamEvent) -> Result<()> {
            Ok(())
        }

        fn pcm(&mut self, frame: PcmFrame<'_>) -> Result<()> {
            self.0.extend_from_slice(frame.bytes);
            Ok(())
        }
    }

    /// `decode --programme all` reads its stream once: every byte once, and
    /// nothing asked of the reader after it said the end; and each programme
    /// comes out as the decode of it alone, which reads the stream a time
    /// for each.
    #[test]
    fn every_programme_is_decoded_from_one_read_of_the_stream() {
        let stream = two_programmes();
        let (read, past_end) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let reader = Counted {
            bytes: io::Cursor::new(stream.clone()),
            read: Arc::clone(&read),
            past_end: Arc::clone(&past_end),
            ended: false,
        };
        let options = StreamOptions {
            on_layout_change: None,
            ..StreamOptions::new("two programmes")
        };
        let mut members = Members::default();
        let end = decode_reader_every(
            Box::new(reader),
            options.clone(),
            Every::Programmes,
            &mut members,
        )
        .expect("every programme decodes");
        assert_eq!(read.load(Ordering::Relaxed), stream.len() as u64);
        assert_eq!(past_end.load(Ordering::Relaxed), 0);
        assert_eq!(end.bytes, stream.len() as u64);
        assert_eq!(members.opened, [0, 1]);
        let ids: Vec<u8> = end.members.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [0, 1]);
        for (id, member) in &end.members {
            assert_eq!(member.exit_code(), 0, "programme {id}");
            let mut alone = Samples::default();
            let mut one = options.clone();
            one.pcm.programme = Some(*id);
            decode_reader(Box::new(io::Cursor::new(stream.clone())), one, &mut alone)
                .expect("the programme decodes alone");
            assert!(
                members.pcm.get(id) == Some(&alone.0),
                "programme {id}: the samples differ from its decode alone"
            );
        }
    }

    /// A TrueHD stream has presentations and refuses `--programme all`, and
    /// an E-AC-3 stream has programmes and refuses every presentation, each
    /// in the words a decode of one refuses it in.
    #[test]
    fn every_member_is_refused_by_the_codec_that_has_none() {
        let thd = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/truehd-20-44k.thd"
        ))
        .expect("the fixture");
        for (bytes, every, words) in [
            (thd, Every::Programmes, EVERY_PROGRAMME_IS_AC3),
            (
                two_programmes(),
                Every::Presentations,
                PRESENTATION_IS_TRUEHD,
            ),
        ] {
            let mut members = Members::default();
            let e = decode_reader_every(
                Box::new(io::Cursor::new(bytes)),
                StreamOptions::new("refused"),
                every,
                &mut members,
            )
            .expect_err("refused");
            assert!(e.to_string().contains(words), "{every:?}: {e}");
            assert!(members.opened.is_empty(), "{every:?}");
        }
    }

    /// The events a sink was told.
    #[derive(Debug, Default)]
    struct Events(Vec<StreamEvent>);

    impl StreamSink for Events {
        fn event(&mut self, event: &StreamEvent) -> Result<()> {
            self.0.push(event.clone());
            Ok(())
        }

        fn pcm(&mut self, _: PcmFrame<'_>) -> Result<()> {
            Ok(())
        }
    }

    /// A change of the channels of programme 1, which is interleaved with
    /// programme 0, is told at the byte its group begins at: where the
    /// independent frame of programme 1 that opens the group is, and not
    /// where the independent frame of that count among all the programmes
    /// is.
    #[test]
    fn a_change_of_layout_is_told_where_the_group_of_its_programme_begins() {
        let zero = eac3_groups("eac3-20-coupled.ec3", 0);
        let mut one = eac3_groups("eac3-71-tones.ec3", 1);
        // 7.1, then 5.1 for twenty groups: the dependent frames left out
        for group in &mut one[10..30] {
            let independent = oadec_eac3::FrameHeader::parse(group)
                .expect("a frame")
                .frame_bytes;
            group.truncate(independent);
        }
        let mut stream = Vec::new();
        let mut starts_of_one = Vec::new();
        for i in 0..zero.len().max(one.len()) {
            stream.extend(zero.get(i).into_iter().flatten());
            if let Some(group) = one.get(i) {
                starts_of_one.push(stream.len() as u64);
                stream.extend(group);
            }
        }
        let options = StreamOptions {
            on_layout_change: None,
            pcm: PcmOptions {
                programme: Some(1),
                ..PcmOptions::default()
            },
            ..StreamOptions::new("a change of layout")
        };
        let mut events = Events::default();
        let mut decoder = StreamDecoder::new(options);
        decoder.push(&stream, &mut events).expect("decoded");
        decoder.finish(&mut events).expect("finished");
        let changes: Vec<(u64, u64)> = events
            .0
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ConfigChange {
                    unit, byte_offset, ..
                } => Some((*unit, *byte_offset)),
                _ => None,
            })
            .collect();
        assert_eq!(changes, [(10, starts_of_one[10])]);
    }

    fn fixture(relative: &str) -> Vec<u8> {
        let path = format!("{}/../{relative}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// Round 7 fix (P4): the stream decode of the core alone keeps the
    /// channels of the first frame's core, as the decode of a source does
    /// (`eac3::r7_core_only`): on two single-substream fixtures laid end to
    /// end, 5.1 then stereo and stereo then 5.1, it delivers the bytes the
    /// decode of the programme to a file writes.
    #[test]
    fn the_core_alone_keeps_the_first_cores_channels_as_it_arrives() {
        let surround = fixture("oadec-cli/tests/fixtures/authored-scene.ec3");
        let stereo = fixture("oadec-eac3/tests/fixtures/eac3-20-coupled.ec3");
        for (name, bytes) in [
            ("loses", [&surround[..], &stereo[..]].concat()),
            ("gains", [&stereo[..], &surround[..]].concat()),
        ] {
            let source = crate::source::Source::memory(name, bytes.clone());
            let mut programme = crate::decode::PcmBytes::default();
            crate::eac3::decode_into(
                &source,
                &crate::eac3::DecodeOptions {
                    format: crate::decode::Format::Pcm,
                    order: crate::decode::Order::Interchange,
                    drop_decoder_delay: false,
                    core_only: false,
                    dither: false,
                    tpnp: true,
                    ecpl_full: false,
                    programme: None,
                    decorrelate: false,
                    aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::None,
                    on_crc_error: None,
                    fill_missing: false,
                    sample_format: None,
                    split_mono: false,
                    bext: false,
                },
                &mut programme,
                &mut io::sink(),
            )
            .expect("the programme decodes");
            let mut options = StreamOptions::new(name);
            options.pcm = PcmOptions {
                core_only: true,
                dither: false,
                ..PcmOptions::default()
            };
            options.on_layout_change = Some(LayoutChange::Fixed);
            let mut delivered = Samples::default();
            let mut decoder = StreamDecoder::new(options);
            for piece in bytes.chunks(5_000) {
                decoder.push(piece, &mut delivered).expect("pushed");
            }
            decoder.finish(&mut delivered).expect("decoded");
            assert_eq!(
                delivered.0.len(),
                programme.bytes.len(),
                "{name}: as many bytes"
            );
            assert!(
                delivered.0 == programme.bytes,
                "{name}: the core alone is not the programme"
            );
        }
    }
}

/// Round 8: the fill of a hybrid-transform coupling channel, from the
/// options of a decode of a stream as it arrives to its programme decoder.
#[cfg(test)]
mod r8_aht_coupling_fill {
    use super::*;

    #[test]
    fn the_fill_asked_for_reaches_the_programme_decoder_of_a_lane() {
        for fill in [
            oadec_eac3::frame::AhtCouplingFill::None,
            oadec_eac3::frame::AhtCouplingFill::Dolby,
        ] {
            let options = StreamOptions {
                pcm: PcmOptions {
                    aht_coupling_fill: fill,
                    ..PcmOptions::default()
                },
                ..StreamOptions::new("a lane")
            };
            for programme in [None, Some(1)] {
                let lane = Ac3Lane::new(&options, 0, programme, false);
                assert_eq!(
                    lane.walk.config().aht_coupling_fill,
                    fill,
                    "{fill:?} {programme:?}"
                );
            }
        }
    }
}
