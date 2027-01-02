//! `oadec decode stream.ec3 --format damf|adm`: the JOC objects of an E-AC-3
//! stream together with their Object Audio Metadata, as a DAMF set or an ADM
//! BWF file.
//!
//! The core decoder yields the downmix channels frame by frame; the QMF bank
//! splits them into 64 subbands, the JOC decoder applies the transmitted
//! reconstruction matrices, and the synthesis bank turns every object back
//! into samples. The LFE is not part of JOC and passes straight through
//! (ETSI TS 103 420 table 47, note).

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use oadec_eac3::program::layout_change_message;
use oadec_eac3::{ChannelLoc, OnCrcError, ProgramDecoder, ProgramFrame, SilenceAllowance};
use oadec_emdf::container::{self, PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_emdf::joc::{Joc, JocError, JocHeader, SparseReading};
use oadec_emdf::oamd::{BedChannel, Oamd};
use oadec_joc::{
    Analysis, BANDS, Carry, Complex, DELAY, JocDecoder, LOW_DELAY, LOW_TAPS, MATRIX_ALIGN,
    Quadrature, SteepReading, Synthesis,
};
use oadec_spatial::program::BLOCK_OFFSET_STEP;
use oadec_spatial::{LossKind, LossLedger, Program, Timeline, WarpMode, declared_warp};
use serde_json::{Value, json};

use crate::behind::{Behind, Joined};
use crate::damf::{
    Options, SetDone, Sets, Sink, SinkSummary, TimedOamd, Warp, note_no_warp_mode_for,
    open_sink_for,
};
use crate::decode::format_duration;
use crate::eac3::{Cut, Rate, RateStop, for_each_cut, for_each_cut_read};
use crate::fill::{self, Fill, Filler};
use crate::integrity::{Findings, JOC_TAIL, Missing, MissingBasis, Verdict};
use crate::joc_part::{
    JocChange, JocGroup, JocSeen, JocWatch, Stop, are_the_same, bed_channels, channel_of,
    is_made_of, stands_after,
};
use crate::missing::{JocCounter, JocSeq, MissingList};
use crate::object_stream::{
    CarrierCrc, Delivery, ObjectCodec, ObjectError, ObjectFinding, ObjectStopReason,
    ObjectStreamOptions, Payload,
};
use crate::pipeline::Ac3Gap;
use crate::source::{Walk, Watcher};

mod ahead;
mod tap;
pub(crate) use ahead::Leading;
use ahead::{Asking, Begins, First, first_behind_channels, look_ahead, own_channels};
pub use oadec_joc::{FirstFrame, GapRule, JocCompat, SpliceRule};
pub use tap::{
    ClipGainStart, JocTap, TapOptions, TapSlot, TapStart, check_tap_dir, tap_args, tap_to_dir,
};

/// Samples the core decoder emits before the first frame's audio proper (the
/// first block's half window). The Dolby decoder drops them; the metadata
/// timing counts from the first frame's first sample as it does.
///
/// Public so that a test can work out from the constants, before it looks at
/// any sample, where an object and the core channel it was made of meet.
pub const DECODER_DELAY: usize = 256;

// Latency compensation drops the first decoder overlap. When PCM already
// contains a silent prefix, restore the window at that join without moving
// the object audio or its metadata on the output timeline.
fn fade_object_start(rows: &mut [i32], channels: usize, written: u64, start: Option<u64>) {
    let Some(first) = start.and_then(|start| written.checked_sub(start)) else {
        return;
    };
    let window = &oadec_eac3::tables::WINDOW_TABLE;
    let gains = &window[first.min(window.len() as u64) as usize..];
    for (row, &gain) in rows.chunks_exact_mut(channels).zip(gains) {
        for sample in row {
            *sample = (f64::from(*sample) * gain).round() as i32;
        }
    }
}

/// What `--joc-compat dolby` says on stderr when the decode follows it: the
/// rules of the mode are what one build of Dolby's object decoder was
/// measured to do (`docs/joc.md` says which were measured and which matched),
/// not a promise about Dolby's decoders (round 8, decision D32(5)).
pub const JOC_COMPAT_DOLBY: &str = "joc compat: dolby (the first frame, a splice and a gap \
     decoded as Dolby Reference Player 4.3 was measured to behave)";

/// What `--joc-compat dolby` says on stderr where it has nothing to act on:
/// a decode that makes no JOC objects. It is not refused, so that one command
/// line serves a batch of streams of every kind.
pub const JOC_COMPAT_NOTHING_TO_DO: &str = "joc compat: dolby changes nothing here: it applies \
     to the JOC objects of an E-AC-3 stream with --format damf or adm, or with --render";

/// What `--joc-compat dolby-unmuted` says on stderr when the decode follows
/// it (round 10): the first frame and a gap as `dolby` has them, a splice as
/// the standard's reading has it, with nothing muted.
pub const JOC_COMPAT_DOLBY_UNMUTED: &str = "joc compat: dolby-unmuted (the first frame and a gap \
     decoded as Dolby Reference Player 4.3 was measured to behave; a splice as the standard \
     reads it, not muted)";

/// What `--joc-compat dolby-unmuted` says on stderr where it has nothing to
/// act on, as [`JOC_COMPAT_NOTHING_TO_DO`] does for `dolby`.
pub const JOC_COMPAT_UNMUTED_NOTHING_TO_DO: &str = "joc compat: dolby-unmuted changes nothing \
     here: it applies to the JOC objects of an E-AC-3 stream with --format damf or adm, or with \
     --render";

/// The line a decode that follows `compat` says once its objects have a
/// pipeline: none under [`JocCompat::Standard`].
#[must_use]
pub const fn compat_line(compat: JocCompat) -> Option<&'static str> {
    match compat {
        JocCompat::Standard => None,
        JocCompat::Dolby => Some(JOC_COMPAT_DOLBY),
        JocCompat::DolbyUnmuted => Some(JOC_COMPAT_DOLBY_UNMUTED),
    }
}

/// The line a decode that makes no JOC objects says under `compat`: none
/// under [`JocCompat::Standard`].
#[must_use]
pub const fn nothing_to_do_line(compat: JocCompat) -> Option<&'static str> {
    match compat {
        JocCompat::Standard => None,
        JocCompat::Dolby => Some(JOC_COMPAT_NOTHING_TO_DO),
        JocCompat::DolbyUnmuted => Some(JOC_COMPAT_UNMUTED_NOTHING_TO_DO),
    }
}

/// The remarks of a decode that makes no JOC objects, with
/// [`nothing_to_do_line`] said under a mode other than [`JocCompat::Standard`]
/// ahead of the first thing the decode says, or by [`finish`](Self::finish) when it ends
/// having said nothing. A decode refused before it says anything -- a stream
/// that cannot be read, a codec an option does not fit, a presentation the
/// stream does not have -- says nothing of a mode it never ran. Under
/// [`JocCompat::Standard`] it is `remarks` to the byte.
pub struct JocCompatRemarks<'a> {
    pending: Option<&'static str>,
    remarks: &'a mut dyn Write,
}

impl<'a> JocCompatRemarks<'a> {
    /// `remarks`, with the line of `compat` pending ([`nothing_to_do_line`]).
    pub fn new(compat: JocCompat, remarks: &'a mut dyn Write) -> Self {
        Self {
            pending: nothing_to_do_line(compat),
            remarks,
        }
    }

    fn say(&mut self) -> io::Result<()> {
        if let Some(line) = self.pending.take() {
            writeln!(self.remarks, "{line}")?;
        }
        Ok(())
    }

    /// The decode has ended without a refusal: the line is said if the
    /// decode said nothing.
    ///
    /// # Errors
    /// When `remarks` cannot be written.
    pub fn finish(mut self) -> io::Result<()> {
        self.say()
    }
}

impl fmt::Debug for JocCompatRemarks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JocCompatRemarks")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl Write for JocCompatRemarks<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.say()?;
        self.remarks.write(buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.say()?;
        self.remarks.write_all(buf)
    }

    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> io::Result<()> {
        self.say()?;
        self.remarks.write_fmt(args)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.remarks.flush()
    }
}

/// Samples a change of the clip gain takes: the first block of a frame.
const CLIP_GAIN_RAMP: usize = 256;

/// Frames the writer of the object output is handed at a time.
const FRAMES_PER_BATCH: usize = 8;

/// The clip gain at sample `at` of what a frame decodes to, `before` being
/// the gain of the frame before it.
///
/// Clause 6.3.3.2 gives the gain a value and no use. Read off the object
/// output of the Dolby decoder, which is run as it stands, the gain of a frame
/// is reached in a straight line over the first 256 samples the frame decodes
/// to, from the gain of the frame before, and held for the rest of the frame:
/// 65 changes on one stream give 0,029, 0,092, 0,154 of the way in the first
/// three steps of 16 samples and all of it from the 256th sample, on the LFE
/// and on the objects alike (`docs/joc.md`).
fn clip_gain_at(before: f64, of_the_frame: f64, at: usize) -> f64 {
    if at >= CLIP_GAIN_RAMP {
        of_the_frame
    } else {
        before + (of_the_frame - before) * (at as f64 / CLIP_GAIN_RAMP as f64)
    }
}

/// A sample in 24 bits: `v` of full scale, rounded half away from zero and
/// held to the 24-bit range; 0 for NaN.
///
/// It is `(v * 2^23).round().clamp(-2^23, 2^23 - 1) as i32` without the call
/// of the C runtime's `round` that SSE2 has no instruction for. The value is
/// held to the range first, which moves nothing the rounding would not have
/// put at the same end, then cut to an `i32` toward zero, a cut that is exact
/// in the range, and moved a step away from zero when it lost half a step or
/// more. The step is taken without a branch: which way a sample rounds is as
/// good as random, and a branch on it is mispredicted half the time.
fn to_i24(v: f64) -> i32 {
    let x = v * 8_388_608.0;
    if x.is_nan() {
        return 0;
    }
    let x = x.clamp(-8_388_608.0, 8_388_607.0);
    let cut = x as i32;
    let lost = x - f64::from(cut);
    cut + i32::from(lost >= 0.5) - i32::from(lost <= -0.5)
}

/// Puts the samples of an element on its queue, but for the first `to_drop`
/// of them, which are the delay of the decoder and are no part of the output.
fn queue_up(
    queue: &mut VecDeque<f64>,
    to_drop: &mut usize,
    mut samples: impl Iterator<Item = f64>,
) {
    while *to_drop > 0 {
        if samples.next().is_none() {
            return;
        }
        *to_drop -= 1;
    }
    queue.extend(samples);
}

/// Takes `n` rows off the queues into `rows`: a sample of every element in
/// turn, as 24-bit values. A queue that has run short gives silence for what
/// it does not have. `rows` is made the size of the rows and keeps what it
/// has allocated: one buffer serves every frame of a delivery.
fn rows_off(queues: &mut [VecDeque<f64>], n: usize, rows: &mut Vec<i32>) {
    let elements = queues.len();
    rows.clear();
    rows.resize(n * elements, 0);
    for (element, queue) in queues.iter_mut().enumerate() {
        let have = n.min(queue.len());
        for (row, sample) in rows.chunks_exact_mut(elements).zip(queue.drain(..have)) {
            row[element] = to_i24(sample);
        }
    }
}

/// The element each of the `objects` JOC objects of a stream is written as,
/// and none for an object the program does not use.
fn object_elements(sources: &[Source], objects: usize) -> Vec<Option<usize>> {
    (0..objects)
        .map(|object| {
            sources
                .iter()
                .position(|s| matches!(s, Source::Object(o) if *o == object))
        })
        .collect()
}

/// Where each output element comes from.
#[derive(Debug, Clone, Copy)]
enum Source {
    /// A coded core channel (the LFE).
    Core(usize),
    /// A JOC object.
    Object(usize),
    /// A coded core channel, heard where the programme has no objects.
    Channel(usize),
}

/// Samples over which the objects and the channels take each other's place:
/// the overlap of the transform at a splice of the core, in which the core
/// itself goes from the one programme to the other.
const CROSSFADE: u64 = DECODER_DELAY as u64;

/// Objects from which a frame's objects are shared with [`Helpers`].
const OBJECTS_TO_SHARE: usize = 4;

/// Threads that make objects beside the pipeline's own.
const OBJECT_HELPERS: usize = 2;

/// An object of a frame that is shared: its synthesis bank, and the samples
/// the bank made of the frame.
struct ObjectWork {
    bank: Box<Synthesis>,
    out: Vec<f64>,
}

/// The objects of one frame, for whichever thread is free to take the next.
///
/// The matrices and the downmix subbands are ready and only read. An object
/// has a bank of its own, run over the time slots in their order by the one
/// thread that takes the object; nothing one object makes is read by
/// another. So the samples do not depend on who made them.
struct SharedFrame {
    joc: JocDecoder,
    /// The downmix subbands, time slot after time slot, `inputs` channels each.
    slots: Vec<[Complex; BANDS]>,
    inputs: usize,
    /// Each locked once, by the thread that `next` gave its number.
    objects: Vec<Mutex<ObjectWork>>,
    next: AtomicUsize,
}

impl SharedFrame {
    /// Makes objects until none is left to take.
    fn work(&self) {
        let mut slot = [Complex::default(); BANDS];
        loop {
            let obj = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(object) = self.objects.get(obj) else {
                return;
            };
            let mut object = object.lock().expect("an object is taken once");
            let ObjectWork { bank, out } = &mut *object;
            for (ts, (input, pcm)) in self
                .slots
                .chunks_exact(self.inputs)
                .zip(out.as_chunks_mut::<BANDS>().0)
                .enumerate()
            {
                self.joc.reconstruct_object(obj, ts, input, &mut slot);
                bank.step(&slot, pcm);
            }
        }
    }
}

/// Threads that make the objects of a frame together with the pipeline.
///
/// A frame goes to them for the time it takes and comes back whole: between
/// frames the matrices and the banks are the pipeline's, for a splice, a
/// reset or the flush.
struct Helpers(Vec<Helper>);

struct Helper {
    to: Option<Sender<Arc<SharedFrame>>>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Helpers {
    /// Begins the threads, each made by a `builder`. One the system does not
    /// give is done without: the others make its objects, or the pipeline.
    fn start(builder: impl Fn() -> Builder) -> Self {
        let helpers = (0..OBJECT_HELPERS).map_while(|_| Helper::start(builder()).ok());
        Self(helpers.collect())
    }

    /// Makes every object of `frame` and gives it back.
    fn run(&mut self, frame: SharedFrame) -> SharedFrame {
        let frame = Arc::new(frame);
        for helper in &mut self.0 {
            helper.send(Arc::clone(&frame));
        }
        frame.work();
        for helper in &mut self.0 {
            helper.wait();
        }
        Arc::into_inner(frame).expect("a helper lets go of a frame before it says so")
    }
}

impl Helper {
    fn start(builder: Builder) -> std::io::Result<Self> {
        let (to, frames) = channel::<Arc<SharedFrame>>();
        let (say, done) = channel();
        let thread = builder.spawn(move || {
            for frame in frames {
                frame.work();
                drop(frame);
                if say.send(()).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            to: Some(to),
            done,
            thread: Some(thread),
        })
    }

    fn send(&mut self, frame: Arc<SharedFrame>) {
        if self.to.as_ref().is_none_or(|to| to.send(frame).is_err()) {
            self.join();
        }
    }

    fn wait(&mut self) {
        if self.done.recv().is_err() {
            self.join();
            unreachable!("a helper hangs up only by a panic");
        }
    }

    /// Joins the thread; its panic, if it had one, goes on from here.
    fn join(&mut self) {
        drop(self.to.take());
        if let Some(thread) = self.thread.take()
            && let Err(panic) = thread.join()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.to.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Pipeline {
    share_synthesis: bool,
    joc: JocDecoder,
    analysis: Vec<Analysis>,
    synthesis: Vec<Box<Synthesis>>,
    /// The threads that make objects beside this one, once a frame has
    /// objects enough to share; with the buffers a shared frame takes along:
    /// the downmix subbands, and the samples of every object.
    helpers: Option<Helpers>,
    frame_slots: Vec<[Complex; BANDS]>,
    object_samples: Vec<Vec<f64>>,
    /// Coded channel index of every JOC input channel.
    joc_inputs: Vec<usize>,
    /// The coded channels, in their order: every frame group is fed in it.
    chans: Vec<ChannelLoc>,
    sources: Vec<Source>,
    /// Per JOC object: the element it is written as, where the program uses
    /// it.
    object_element: Vec<Option<usize>>,
    /// Per element: samples waiting to be written, already aligned.
    queues: Vec<VecDeque<f64>>,
    /// Per element: samples still to drop at the start for alignment.
    to_drop: Vec<usize>,
    slots_in: Vec<[Complex; BANDS]>,
    slots_out: Vec<[Complex; BANDS]>,
    frames: u64,
    /// Frames whose sequence counter said the stream had been spliced, so the
    /// matrix history before them was forgotten (clause 6.3.3.3).
    splices: u64,
    /// Frames whose sequence counter did not follow the previous one and did
    /// not say so with a zero. Reported, and acted on only under
    /// [`GapRule::ResetRamp`]: the counter wraps at 1 023 and a stream that
    /// simply miscounts is not a splice.
    seq_gaps: u64,
    next_seq: Option<u16>,
    /// One per JOC input channel: holds the subband samples back so that
    /// they meet the matrix they were coded with, and takes the 90-degree
    /// phase shift back out of the channels that carry one.
    quad: Vec<Quadrature>,
    /// Subband samples once they are through it.
    slots_rot: Vec<[Complex; BANDS]>,
    /// Samples of decoder delay that costs.
    low_delay: usize,
    /// `joc_clipgain` of the frame in flight, or 1 while it is switched off;
    /// between frames, of the frame before, which the next one starts from.
    clip_gain: f64,
    /// Whether to restore the level the encoder took off (`--no-clip-gain`
    /// turns it off, for measuring the difference).
    apply_clip_gain: bool,
    /// What each JOC input channel carries into its [`Quadrature`]; told to a
    /// tap.
    carry: Vec<Carry>,
    /// Time slots the matrices are held back by; told to a tap.
    lag: usize,
    /// At a splice, clear the analysis, quadrature and synthesis banks as
    /// well as the matrix history ([`TapOptions::reset_banks`]). Off but for
    /// a measurement that asks for it.
    reset_banks: bool,
    /// What a zero of the sequence counter after the first frame does
    /// ([`SpliceRule`]): [`SpliceRule::ResetRamp`] but under
    /// `--joc-compat dolby` or a measurement that asks for the other.
    splice: SpliceRule,
    /// What a sequence counter that skips without a zero does
    /// ([`GapRule`]): [`GapRule::Ignore`] but under `--joc-compat dolby` or a
    /// measurement that asks for the other.
    gap: GapRule,
    /// Where the clip gain of the first frame starts from
    /// ([`TapOptions::clip_gain_start`]).
    clip_gain_start: ClipGainStart,
    /// The programme has no objects now: the channels are heard.
    flat: bool,
    /// The next payload is the first after such a part.
    joined: bool,
    /// Samples of the core taken in, and rows given out.
    fed: u64,
    taken: u64,
    /// Where the channels or the objects come in, in the order they were made.
    turns: Vec<Turn>,
    /// Payloads come again, and nothing has said yet where the objects are:
    /// the channels play on.
    unplaced: bool,
}

/// The channels or the objects come in over the [`CROSSFADE`] rows from `at`
/// on, from the part the channels have there.
#[derive(Debug, Clone, Copy)]
struct Turn {
    at: u64,
    from: f64,
    to: f64,
}

/// `--joc-low-band`: how the lowest subband of a channel that carries the
/// 90-degree phase shift is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JocLowBand {
    /// Corrected the way the Dolby decoder corrects it, or rotated with the
    /// other subbands under `--flat-quadrature` (the default).
    Filtered,
    /// Left alone while every other subband is rotated: the other end of the
    /// measurement the correction was fitted between.
    Untouched,
}

impl JocLowBand {
    const fn name(self) -> &'static str {
        match self {
            Self::Filtered => "filtered",
            Self::Untouched => "untouched",
        }
    }
}

/// `--joc-phase`: which downmix channels carry the 90-degree phase shift and
/// which way it is taken out, instead of what the downmix configuration says.
/// Written `CH,CH:-` or `CH,CH:+` (rotated back by -j or by +j), or `none`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JocPhase {
    channels: Vec<usize>,
    plus: bool,
}

/// Why a `--joc-phase` value was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JocPhaseError {
    /// No `:` between the channels and the direction.
    NoSign,
    /// A direction other than `+` or `-`.
    Sign(String),
    /// A channel that is not a number.
    Channel(String),
}

impl fmt::Display for JocPhaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSign => write!(f, "expected CH,CH:-, CH,CH:+ or none"),
            Self::Sign(sign) => write!(f, "the direction {sign:?} is neither + nor -"),
            Self::Channel(ch) => write!(f, "{ch:?} is not a channel index"),
        }
    }
}

impl std::error::Error for JocPhaseError {}

impl JocPhase {
    /// Parses what `OADEC_JOC_PHASE` took, and refuses anything else.
    pub fn parse(spec: &str) -> Result<Self, JocPhaseError> {
        let spec = spec.trim();
        if spec == "none" {
            return Ok(Self {
                channels: Vec::new(),
                plus: false,
            });
        }
        let (channels, sign) = spec.split_once(':').ok_or(JocPhaseError::NoSign)?;
        let plus = match sign.trim() {
            "+" => true,
            "-" => false,
            other => return Err(JocPhaseError::Sign(other.to_string())),
        };
        let channels = channels
            .split(',')
            .map(|ch| {
                ch.trim()
                    .parse()
                    .map_err(|_| JocPhaseError::Channel(ch.trim().to_string()))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { channels, plus })
    }
}

impl fmt::Display for JocPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.channels.is_empty() {
            return write!(f, "none");
        }
        let channels: Vec<String> = self.channels.iter().map(ToString::to_string).collect();
        write!(
            f,
            "{}:{}",
            channels.join(","),
            if self.plus { '+' } else { '-' }
        )
    }
}

/// `--joc-low-fir`: an operator on the lowest subband of the channels that
/// carry the 90-degree phase shift, instead of the one measured on the Dolby
/// decoder. A file of a tap a line, real part then imaginary part, the first
/// line the tap that meets the newest time slot. There is an odd number of
/// them, so that one is the middle, and at least as many as the operator
/// there is has: every channel is held back by half the length, and a matrix
/// cannot be had before its frame is read.
#[derive(Debug, Clone, PartialEq)]
pub struct JocLowFir {
    /// The file as it was named.
    file: String,
    taps: Vec<Complex>,
}

/// Why a `--joc-low-fir` was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JocLowFirError {
    /// The file could not be read.
    Read { file: String, why: String },
    /// A line that is not two finite numbers.
    Line { line: usize, text: String },
    /// A number of taps without a middle, or too few.
    Taps(usize),
}

impl fmt::Display for JocLowFirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { file, why } => write!(f, "cannot read {file}: {why}"),
            Self::Line { line, text } => write!(
                f,
                "line {line} is not a real part and an imaginary part: {text:?}"
            ),
            Self::Taps(n) => write!(
                f,
                "{n} taps: an operator has an odd number of them, {LOW_TAPS} or more"
            ),
        }
    }
}

impl std::error::Error for JocLowFirError {}

impl JocLowFir {
    /// Reads the file a `--joc-low-fir` names.
    pub fn read(file: &str) -> Result<Self, JocLowFirError> {
        let text = std::fs::read_to_string(file).map_err(|e| JocLowFirError::Read {
            file: file.to_string(),
            why: e.to_string(),
        })?;
        Self::parse(file, &text)
    }

    /// The operator a text holds; `file` is what the announcement calls it.
    /// Empty lines are passed over.
    pub fn parse(file: &str, text: &str) -> Result<Self, JocLowFirError> {
        let mut taps = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace().map(str::parse::<f64>);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(re)), Some(Ok(im)), None) if re.is_finite() && im.is_finite() => {
                    taps.push(Complex { re, im });
                }
                _ => {
                    return Err(JocLowFirError::Line {
                        line: i + 1,
                        text: line.to_string(),
                    });
                }
            }
        }
        Self::new(file, taps)
    }

    /// An operator that did not come of a file; `name` is what the
    /// announcement calls it.
    pub fn new(name: &str, taps: Vec<Complex>) -> Result<Self, JocLowFirError> {
        if taps.len().is_multiple_of(2) || taps.len() < LOW_TAPS {
            return Err(JocLowFirError::Taps(taps.len()));
        }
        Ok(Self {
            file: name.to_string(),
            taps,
        })
    }

    /// Time slots it reaches either side of its middle.
    fn reach(&self) -> usize {
        self.taps.len() / 2
    }
}

/// One measurement override, as the stderr line and the loss report name it.
#[derive(Debug, Clone, PartialEq)]
struct Override {
    flag: &'static str,
    value: Value,
    default: Value,
}

/// A JSON value as a person reads it: a string without its quotes.
fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// Options specific to the JOC reconstruction and its E-AC-3 carrier.
/// Measurement overrides are announced on stderr and recorded in the loss report.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JocOverrides {
    /// `--joc-lag`: time slots the matrices are held back by.
    pub lag: Option<usize>,
    /// `--joc-low-band`.
    pub low_band: Option<JocLowBand>,
    /// `--joc-phase`.
    pub phase: Option<JocPhase>,
    /// `--joc-low-fir`.
    pub low_fir: Option<JocLowFir>,
    /// The carrier's CRC policy. `None` conceals failed syncframes.
    pub on_crc_error: Option<oadec_eac3::OnCrcError>,
}

impl JocOverrides {
    /// Time slots every channel is held back by: the reach of the operator
    /// on the lowest subband.
    fn reach(&self) -> usize {
        self.low_fir.as_ref().map_or(LOW_DELAY, JocLowFir::reach)
    }

    /// Time slots the matrices are held back by when `--joc-lag` does not say
    /// otherwise: what the operator holds the samples back by, less the
    /// measured alignment. With the operator there is that is nothing; a
    /// longer one from `--joc-low-fir` holds the samples back further and the
    /// matrices follow. `MATRIX_ALIGN` has this one consumer, so the flag
    /// moves the alignment without touching the source.
    fn default_lag(&self) -> usize {
        self.reach() - MATRIX_ALIGN
    }

    /// The overrides given, as the stderr line and the loss report name them.
    fn list(&self) -> Vec<Override> {
        let mut out = Vec::new();
        if let Some(lag) = self.lag {
            out.push(Override {
                flag: "joc-lag",
                value: json!(lag),
                default: json!(self.default_lag()),
            });
        }
        if let Some(band) = self.low_band {
            out.push(Override {
                flag: "joc-low-band",
                value: json!(band.name()),
                default: json!(JocLowBand::Filtered.name()),
            });
        }
        if let Some(phase) = &self.phase {
            out.push(Override {
                flag: "joc-phase",
                value: json!(phase.to_string()),
                default: json!("3,4:- for downmix configurations 3 and 4, none otherwise"),
            });
        }
        if let Some(fir) = &self.low_fir {
            out.push(Override {
                flag: "joc-low-fir",
                value: json!(format!("{} ({} taps)", fir.file, fir.taps.len())),
                default: json!(format!("the {LOW_TAPS} taps measured on the Dolby decoder")),
            });
        }
        out
    }

    /// The stderr line naming every override given, or `None` when there is none.
    pub(crate) fn line(&self) -> Option<String> {
        let list = self.list();
        if list.is_empty() {
            return None;
        }
        let parts: Vec<String> = list
            .iter()
            .map(|o| {
                format!(
                    "{} {} (default {})",
                    o.flag,
                    plain(&o.value),
                    plain(&o.default)
                )
            })
            .collect();
        Some(format!("measurement overrides: {}", parts.join("; ")))
    }

    /// The overrides as the loss report records them; empty when there is none.
    pub(crate) fn json(&self) -> Vec<Value> {
        self.list()
            .into_iter()
            .map(|o| json!({"flag": o.flag, "value": o.value, "default": o.default}))
            .collect()
    }
}

/// What each JOC downmix channel carries. Configurations 3 and 4 of table 47
/// hand the surround pair over with a 90-degree phase shift; rotating Ls and
/// Rs back by -j puts the objects in phase with the source (measured on the
/// encoder round trip, see `docs/evidence`). Every channel gets a
/// [`Quadrature`] whether or not it carries a shift, because they all need
/// the same hold for the matrix alignment. `--joc-phase` overrides which
/// channels are shifted and `--joc-low-band untouched` selects the third
/// reading of the shift, both for measuring.
fn carries(dmx_config: u8, channels: usize, flat: bool, overrides: &JocOverrides) -> Vec<Carry> {
    let shift = |plus| match (flat, overrides.low_band) {
        (_, Some(JocLowBand::Untouched)) => Carry::FlatAbove { plus },
        (true, _) => Carry::Flat { plus },
        (false, _) => Carry::Shifted { plus },
    };
    let mut spec: Vec<(usize, bool)> = match &overrides.phase {
        None if matches!(dmx_config, 3 | 4) => vec![(3, false), (4, false)],
        None => Vec::new(),
        Some(phase) => phase.channels.iter().map(|&ch| (ch, phase.plus)).collect(),
    };
    spec.retain(|&(ch, _)| ch < channels);
    let mut out = vec![Carry::Plain; channels];
    for (ch, plus) in spec {
        out[ch] = shift(plus);
    }
    out
}

impl Pipeline {
    fn routing(
        joc: &JocHeader,
        program: &Program,
        chans: &[ChannelLoc],
        remarks: &mut dyn Write,
    ) -> Result<(Vec<usize>, Vec<Source>)> {
        let mut joc_inputs = vec![usize::MAX; joc.num_channels];
        for (coded, loc) in chans.iter().enumerate() {
            if let Some(i) = loc.joc_input(joc.dmx_config)
                && i < joc.num_channels
            {
                joc_inputs[i] = coded;
            }
        }
        if joc_inputs.contains(&usize::MAX) {
            return Err(MissingDownmix {
                dmx_config: joc.dmx_config,
                missing: joc_inputs
                    .iter()
                    .enumerate()
                    .filter(|&(_, &coded)| coded == usize::MAX)
                    .map(|(i, _)| ChannelLoc::joc_input_name(joc.dmx_config, i).unwrap_or("?"))
                    .collect(),
                channels: chans.iter().map(|c| c.name()).collect(),
            }
            .into());
        }
        let lfe = chans.iter().position(|c| *c == ChannelLoc::Lfe);
        // element order: beds, then ISF, then dynamic objects (as the program lists them)
        let mut sources = Vec::new();
        let mut next_object = 0usize;
        for ch in program.bed_channels() {
            if ch == BedChannel::LFE || ch == BedChannel::LFE2 {
                let Some(l) = lfe else {
                    bail!("the program has an LFE bed but the core stream has no LFE channel");
                };
                sources.push(Source::Core(l));
            } else {
                sources.push(Source::Object(next_object));
                next_object += 1;
            }
        }
        for _ in 0..program.isf_objects + program.dynamic_objects {
            sources.push(Source::Object(next_object));
            next_object += 1;
        }
        if next_object > joc.num_objects {
            bail!(
                "the program needs {} JOC objects but the stream carries {}",
                next_object,
                joc.num_objects
            );
        }
        if next_object < joc.num_objects {
            writeln!(
                remarks,
                "warning: the stream carries {} JOC objects, the program uses {}",
                joc.num_objects, next_object
            )?;
        }
        Ok((joc_inputs, sources))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the pipeline has this many inputs"
    )]
    fn new(
        joc: &JocHeader,
        program: &Program,
        chans: &[ChannelLoc],
        clip_gain: bool,
        flat_quadrature: bool,
        steep: SteepReading,
        overrides: &JocOverrides,
        remarks: &mut dyn Write,
    ) -> Result<Self> {
        let (joc_inputs, sources) = Self::routing(joc, program, chans, remarks)?;
        let elements = sources.len();
        let object_element = object_elements(&sources, joc.num_objects);
        let carry = carries(joc.dmx_config, joc.num_channels, flat_quadrature, overrides);
        // every stream goes through the filter bank, whether or not it
        // carries a phase shift, because the matrix alignment needs the delay
        let low_delay = overrides.reach() * BANDS;
        let to_drop = sources
            .iter()
            .map(|s| match s {
                Source::Core(_) => DECODER_DELAY,
                Source::Object(_) => DECODER_DELAY + DELAY + low_delay,
                Source::Channel(_) => unreachable!("a programme has objects first"),
            })
            .collect();
        let mut joc_decoder = JocDecoder::new(joc.num_channels, joc.num_objects);
        let lag = overrides.lag.unwrap_or_else(|| overrides.default_lag());
        joc_decoder.set_lag(lag);
        joc_decoder.set_steep_reading(steep);
        Ok(Self {
            share_synthesis: true,
            joc: joc_decoder,
            analysis: (0..joc.num_channels).map(|_| Analysis::new()).collect(),
            synthesis: (0..joc.num_objects)
                .map(|_| Box::new(Synthesis::new()))
                .collect(),
            helpers: None,
            frame_slots: Vec::new(),
            object_samples: Vec::new(),
            joc_inputs,
            chans: chans.to_vec(),
            sources,
            object_element,
            queues: (0..elements).map(|_| VecDeque::new()).collect(),
            to_drop,
            slots_in: vec![[Complex::default(); BANDS]; joc.num_channels],
            slots_out: vec![[Complex::default(); BANDS]; joc.num_objects],
            frames: 0,
            splices: 0,
            seq_gaps: 0,
            next_seq: None,
            quad: carry
                .iter()
                .map(|c| match &overrides.low_fir {
                    Some(fir) => Quadrature::with_operator(*c, &fir.taps),
                    None => Quadrature::new(*c),
                })
                .collect(),
            slots_rot: vec![[Complex::default(); BANDS]; joc.num_channels],
            low_delay,
            clip_gain: 1.0,
            apply_clip_gain: clip_gain,
            carry,
            lag,
            reset_banks: false,
            splice: SpliceRule::default(),
            gap: GapRule::default(),
            clip_gain_start: ClipGainStart::One,
            flat: false,
            joined: false,
            fed: 0,
            taken: 0,
            turns: Vec::new(),
            unplaced: false,
        })
    }

    /// The objects end with the frame fed last: from the next one on the
    /// channels `chans` of the core are heard, each at its own place. Gives
    /// what the rows have more from here on, in the order of the columns:
    /// nothing where the channels have been heard before.
    fn objects_end(&mut self, chans: &[ChannelLoc]) -> Vec<BedChannel> {
        self.flat = true;
        self.unplaced = false;
        self.turn(self.fed.saturating_sub(DECODER_DELAY as u64), 1.0);
        let heard = |s: &Source| matches!(s, Source::Channel(_));
        if self.sources.iter().any(heard) {
            return Vec::new();
        }
        let beds = bed_channels(chans).expect("the watch lets no other channels through");
        let given = self.fed.saturating_sub(DECODER_DELAY as u64);
        let mut added = Vec::new();
        for (ch, bed) in beds.into_iter().enumerate() {
            self.sources.push(Source::Channel(ch));
            self.queues
                .push(std::iter::repeat_n(0.0, (given - self.taken) as usize).collect());
            self.to_drop
                .push((DECODER_DELAY as u64).saturating_sub(self.fed) as usize);
            added.push(bed);
        }
        added
    }

    /// The programme begins with channels alone, all of them heard from the
    /// first row on: [`Self::objects_end`] without anything before it.
    fn channels_begin(&mut self) -> Vec<BedChannel> {
        let added = self.objects_end(&self.chans.clone());
        self.turns = vec![Turn {
            at: 0,
            from: 1.0,
            to: 1.0,
        }];
        added
    }

    /// Objects begin again with the next frame. The channels play on until
    /// [`Self::objects_placed`] says from where the objects have a place.
    fn objects_begin(&mut self) {
        if std::mem::take(&mut self.flat) {
            self.joined = true;
            self.unplaced = true;
        }
    }

    /// The objects that began again have their first place at row `at`: they
    /// come in from there on.
    fn objects_placed(&mut self, at: u64) {
        self.unplaced = false;
        self.turn(at, 0.0);
    }

    /// The channels go to the part `to` of the rows from row `at` on, whatever
    /// was to come there: the turn made last holds.
    fn turn(&mut self, at: u64, to: f64) {
        let from = self.channels_at(at);
        self.turns.push(Turn { at, from, to });
    }

    /// The part the channels have in row `row`; the objects have the rest.
    fn channels_at(&self, row: u64) -> f64 {
        let Some(turn) = self.turns.iter().rev().find(|turn| turn.at <= row) else {
            return 0.0;
        };
        let way = ((row - turn.at) as f64 + 0.5) / CROSSFADE as f64;
        turn.from + (turn.to - turn.from) * way.min(1.0)
    }

    /// How many of the rows given out, counted from the last, were made with
    /// silence after the end of the stream: those the filter banks held back
    /// ([`JOC_TAIL`]), from the first on that has objects in it. The channels
    /// are decoded to their end.
    fn flushed_tail(&self) -> u64 {
        if self.turns.is_empty() {
            return JOC_TAIL.min(self.taken);
        }
        (1..=JOC_TAIL.min(self.taken))
            .rev()
            .find(|back| self.channels_at(self.taken - back) < 1.0)
            .unwrap_or(0)
    }

    /// Follows the three rules of `compat`: where the first frame starts
    /// from, what a splice does and what a gap does.
    fn set_compat(&mut self, compat: JocCompat) {
        self.joc.set_first_frame(compat.first_frame());
        self.splice = compat.splice();
        self.gap = compat.gap();
    }

    /// Feeds one frame of core PCM (per coded channel) and its JOC payload.
    fn frame(&mut self, pcm: &[&[f32]], joc: Option<&Joc>) {
        self.frame_tapped(pcm, joc, None);
    }

    /// [`Self::frame`], telling `tap` what every time slot held.
    fn frame_tapped(&mut self, pcm: &[&[f32]], joc: Option<&Joc>, tap: Option<&mut dyn JocTap>) {
        let samples = pcm[0].len();
        let num_ts = samples / BANDS;
        // what this frame starts from: a frame without a payload keeps it, and
        // the first frame starts from 1 unless it is to start from its own
        let before = self.clip_gain;
        let before = match joc {
            Some(j)
                if self.frames == 0
                    && self.apply_clip_gain
                    && self.clip_gain_start == ClipGainStart::OwnValue =>
            {
                j.clipgain
            }
            _ => before,
        };
        let mut reset = false;
        let mut mute = false;
        match joc {
            Some(j) if self.joined => {
                // no splice of `--joc-compat`: the channels play up to here,
                // and silence or a ramp from zero would be a hole in the sound
                self.joc.adopt(j);
                self.joc.update(j, num_ts);
                self.next_seq = Some(Joc::seq_count_after(j.seq_count));
                self.clip_gain = if self.apply_clip_gain {
                    j.clipgain
                } else {
                    1.0
                };
            }
            Some(j) => {
                // Clause 6.3.3.3: the sequence counter increments every frame
                // and wraps to 1 at 1 023; zero means the first frame of the
                // bitstream or the first frame after a splice. The matrices
                // from before a splice do not belong to what follows it, and
                // clause 6.6.5 requires the history to be zero before the
                // first frame, so it is forgotten here.
                if j.seq_count == 0 && self.frames > 0 {
                    // Dolby's decoder mutes the frame that restarts the
                    // counter instead (round 8, H-A1), and every zero of a
                    // run of zeros as well (round 8, M9.4)
                    mute = self.splice == SpliceRule::MuteKeepOwn;
                    if !mute {
                        self.joc.reset();
                    }
                    if self.reset_banks {
                        self.reset_the_banks();
                    }
                    reset = true;
                    self.splices += 1;
                } else if let Some(next) = self.next_seq
                    && j.seq_count != next
                {
                    self.seq_gaps += 1;
                    // and ramps the frame after a gap from zero (round 8,
                    // H-A2), with nothing muted and the banks left alone
                    if self.gap == GapRule::ResetRamp {
                        self.joc.reset();
                    }
                }
                self.next_seq = Some(Joc::seq_count_after(j.seq_count));
                if mute {
                    // the frame's matrices become the history, the frame
                    // itself gives no object out
                    self.joc.mute(j, num_ts);
                } else {
                    self.joc.update(j, num_ts);
                }
                self.clip_gain = if self.apply_clip_gain {
                    j.clipgain
                } else {
                    1.0
                };
            }
            None => {
                self.joc.hold(num_ts);
                // the frame is there and had its number, though its payload is
                // not: only a frame that is missing leaves a gap
                self.next_seq = self.next_seq.map(Joc::seq_count_after);
                if self.flat {
                    // the level of the channels is as coded
                    self.clip_gain = 1.0;
                    self.next_seq = None;
                }
            }
        }
        self.joined &= joc.is_none();
        // Clause 6.3.3.2 gives the clip gain and never says what to do with
        // it. Encoding the same master at two levels shows the encoder
        // divides the whole downmix, LFE included, by it: the coded core came
        // out at exactly `scale / joc_clipgain` in every frame. The object
        // program is therefore restored by multiplying it back, while the
        // backwards-compatible core stays as coded. It is multiplied back
        // where the Dolby decoder has it: into the downmix as the core
        // decodes it, before the objects are made of it, and on the way from
        // the gain of the frame before over the first block of the frame.
        // See `docs/joc.md`.
        let of_the_frame = self.clip_gain;
        let gain = |at: usize| clip_gain_at(before, of_the_frame, at);
        if self.share_synthesis && tap.is_none() && self.synthesis.len() >= OBJECTS_TO_SHARE {
            self.objects_shared(pcm, num_ts, &gain);
        } else {
            self.objects(pcm, num_ts, &gain, joc, tap, reset, before, of_the_frame);
        }
        for (e, source) in self.sources.iter().enumerate() {
            if let Source::Core(ch) | Source::Channel(ch) = *source {
                queue_up(
                    &mut self.queues[e],
                    &mut self.to_drop[e],
                    pcm[ch]
                        .iter()
                        .enumerate()
                        .map(|(at, &v)| f64::from(v) * gain(at)),
                );
            }
        }
        self.frames += 1;
        self.fed += samples as u64;
    }

    /// The objects of a frame, a time slot at a time: analysis, matrix and
    /// synthesis, and from there onto the queue of the element the object is
    /// written as.
    #[allow(
        clippy::too_many_arguments,
        reason = "what a tap is told of the frame, as the frame had it"
    )]
    fn objects(
        &mut self,
        pcm: &[&[f32]],
        num_ts: usize,
        gain: &dyn Fn(usize) -> f64,
        joc: Option<&Joc>,
        mut tap: Option<&mut dyn JocTap>,
        reset: bool,
        before: f64,
        of_the_frame: f64,
    ) {
        let mut chunk = [0.0f64; BANDS];
        let mut out = [0.0f64; BANDS];
        for ts in 0..num_ts {
            for (k, &coded) in self.joc_inputs.iter().enumerate() {
                for (i, c) in chunk.iter_mut().enumerate() {
                    let at = ts * BANDS + i;
                    *c = f64::from(pcm[coded][at]) * gain(at);
                }
                self.analysis[k].step(&chunk, &mut self.slots_in[k]);
            }
            for (k, q) in self.quad.iter_mut().enumerate() {
                q.step(&self.slots_in[k], &mut self.slots_rot[k]);
            }
            self.joc
                .reconstruct(ts, &self.slots_rot, &mut self.slots_out);
            if let Some(tap) = tap.as_deref_mut() {
                tap.slot(&TapSlot {
                    frame: self.frames,
                    ts,
                    seq_count: joc.map(|j| j.seq_count),
                    reset,
                    flush: false,
                    payload: joc,
                    downmix: &self.slots_rot,
                    objects: &self.slots_out,
                    decoder: &self.joc,
                    clip_gain_before: before,
                    clip_gain: of_the_frame,
                });
            }
            for (obj, syn) in self.synthesis.iter_mut().enumerate() {
                syn.step(&self.slots_out[obj], &mut out);
                if let Some(e) = self.object_element[obj] {
                    queue_up(
                        &mut self.queues[e],
                        &mut self.to_drop[e],
                        out.iter().copied(),
                    );
                }
            }
        }
    }

    /// [`Self::objects`] with the objects shared with [`Helpers`]: the
    /// analysis of every time slot first, then the matrix and the synthesis
    /// of each object over all of them, on whichever thread takes it. Every
    /// bank runs over the same subband samples in the same order, and each
    /// object's samples go onto its own queue in their order, so the queues
    /// hold what they held.
    fn objects_shared(&mut self, pcm: &[&[f32]], num_ts: usize, gain: &dyn Fn(usize) -> f64) {
        let inputs = self.quad.len();
        let mut slots = std::mem::take(&mut self.frame_slots);
        slots.clear();
        slots.resize(inputs * num_ts, [Complex::default(); BANDS]);
        let mut chunk = [0.0f64; BANDS];
        for (ts, rotated) in slots.chunks_exact_mut(inputs).enumerate() {
            for (k, &coded) in self.joc_inputs.iter().enumerate() {
                for (i, c) in chunk.iter_mut().enumerate() {
                    let at = ts * BANDS + i;
                    *c = f64::from(pcm[coded][at]) * gain(at);
                }
                self.analysis[k].step(&chunk, &mut self.slots_in[k]);
            }
            for (k, q) in self.quad.iter_mut().enumerate() {
                q.step(&self.slots_in[k], &mut rotated[k]);
            }
        }
        self.object_samples
            .resize_with(self.synthesis.len(), Vec::new);
        let objects = self
            .synthesis
            .drain(..)
            .zip(self.object_samples.drain(..))
            .map(|(bank, mut out)| {
                out.resize(num_ts * BANDS, 0.0);
                Mutex::new(ObjectWork { bank, out })
            })
            .collect();
        let frame = self
            .helpers
            .get_or_insert_with(|| Helpers::start(Builder::new))
            .run(SharedFrame {
                joc: std::mem::replace(&mut self.joc, JocDecoder::new(0, 0)),
                slots,
                inputs,
                objects,
                next: AtomicUsize::new(0),
            });
        self.joc = frame.joc;
        self.frame_slots = frame.slots;
        for (obj, object) in frame.objects.into_iter().enumerate() {
            let ObjectWork { bank, out } = object.into_inner().expect("no helper panicked");
            if let Some(e) = self.object_element[obj] {
                queue_up(
                    &mut self.queues[e],
                    &mut self.to_drop[e],
                    out.iter().copied(),
                );
            }
            self.synthesis.push(bank);
            self.object_samples.push(out);
        }
    }

    /// Clears every bank: the analysis and quadrature of every downmix
    /// channel and the synthesis of every object.
    fn reset_the_banks(&mut self) {
        self.analysis.iter_mut().for_each(Analysis::reset);
        self.quad.iter_mut().for_each(Quadrature::reset);
        self.synthesis.iter_mut().for_each(|s| s.reset());
    }

    /// Runs zeros through the banks so the objects catch up with the core.
    fn flush(&mut self) {
        self.flush_tapped(None);
    }

    /// [`Self::flush`], telling `tap` what every time slot held.
    fn flush_tapped(&mut self, mut tap: Option<&mut dyn JocTap>) {
        let zeros = vec![
            vec![0.0f32; DECODER_DELAY + DELAY + self.low_delay + BANDS];
            self.joc_inputs.iter().max().map_or(1, |m| m + 1)
        ];
        // the hold keeps the last matrices
        let samples = zeros[0].len() / BANDS * BANDS;
        let mut trimmed: Vec<Vec<f32>> = zeros.into_iter().map(|z| z[..samples].to_vec()).collect();
        for z in &mut trimmed {
            z.truncate(samples);
        }
        let num_ts = samples / BANDS;
        self.joc.hold(num_ts);
        let mut chunk = [0.0f64; BANDS];
        let mut out = [0.0f64; BANDS];
        for ts in 0..num_ts {
            for k in 0..self.joc_inputs.len() {
                self.analysis[k].step(&chunk, &mut self.slots_in[k]);
            }
            for (k, q) in self.quad.iter_mut().enumerate() {
                q.step(&self.slots_in[k], &mut self.slots_rot[k]);
            }
            self.joc
                .reconstruct(ts, &self.slots_rot, &mut self.slots_out);
            if let Some(tap) = tap.as_deref_mut() {
                tap.slot(&TapSlot {
                    frame: self.frames,
                    ts,
                    seq_count: None,
                    reset: false,
                    flush: true,
                    payload: None,
                    downmix: &self.slots_rot,
                    objects: &self.slots_out,
                    decoder: &self.joc,
                    clip_gain_before: self.clip_gain,
                    clip_gain: self.clip_gain,
                });
            }
            for (obj, syn) in self.synthesis.iter_mut().enumerate() {
                syn.step(&self.slots_out[obj], &mut out);
                if let Some(e) = self.object_element[obj] {
                    self.queues[e].extend(out.iter().copied());
                }
            }
            chunk = [0.0; BANDS];
        }
    }

    /// Rows that every element can supply.
    fn ready_rows(&self) -> usize {
        self.queues.iter().map(VecDeque::len).min().unwrap_or(0)
    }

    /// Takes `n` rows of the output into `rows`, and says how many elements
    /// a row has.
    fn take_rows(&mut self, n: usize, rows: &mut Vec<i32>) -> usize {
        if !self.turns.is_empty() {
            let channels: Vec<f64> = (0..n as u64)
                .map(|row| self.channels_at(self.taken + row))
                .collect();
            for (source, queue) in self.sources.iter().zip(&mut self.queues) {
                let weigh = |c: f64| match source {
                    // the LFE of the programme has the gain of its metadata,
                    // that of the channels has none
                    Source::Core(_) | Source::Object(_) => 1.0 - c,
                    Source::Channel(_) => c,
                };
                for (sample, &c) in queue.iter_mut().zip(&channels) {
                    *sample *= weigh(c);
                }
            }
        }
        self.taken += n as u64;
        rows_off(&mut self.queues, n, rows);
        self.queues.len()
    }

    /// Whether `frame` was laid out for the channels the pipeline has.
    fn is_laid_out(&self, frame: &ProgramFrame) -> bool {
        frame.layout.channels == self.chans
    }

    /// Counts frame groups the decoder left out: each had its number.
    fn left_out(&mut self, groups: u64) {
        // 1023 of them are one turn of the counter
        for _ in 0..groups % 1023 {
            self.next_seq = self.next_seq.map(Joc::seq_count_after);
        }
    }

    fn feed_group(&mut self, frame: &ProgramFrame, joc: Option<&Joc>) {
        self.feed_group_tapped(frame, joc, None, |_| ());
    }

    /// [`Self::feed_group`], telling `tap` what every time slot held, and
    /// `fed` the channels the group is fed as.
    fn feed_group_tapped(
        &mut self,
        frame: &ProgramFrame,
        joc: Option<&Joc>,
        tap: Option<&mut dyn JocTap>,
        fed: impl FnOnce(&[&[f32]]),
    ) {
        self.left_out(frame.groups_left_out);
        let same = self.is_laid_out(frame);
        if same && !(self.flat && frame.layout_changed) {
            let channels: Vec<&[f32]> = (0..frame.channels()).map(|i| frame.channel(i)).collect();
            fed(&channels);
            return self.frame_tapped(&channels, joc, tap);
        }
        let silence = vec![0.0; frame.samples()];
        // the channels of the programme alone would be a part of these: the
        // independent substream has the whole sound in the fewest
        let alone = self.flat && !is_made_of(frame, &self.chans);
        let core = &frame.parts[0];
        let of = |loc: ChannelLoc| {
            if alone {
                let coded = core.locations.iter().position(|own| *own == loc)?;
                Some(&core.decoded.pcm[coded][..])
            } else {
                channel_of(frame, loc)
            }
        };
        let channels: Vec<&[f32]> = (self.chans.iter())
            .map(|loc| of(*loc).unwrap_or(&silence))
            .collect();
        fed(&channels);
        self.frame_tapped(&channels, joc, tap);
    }

    /// A frame group that is missing before `frame`, of silence: the matrices
    /// hold and the counter moves on, as at a concealed one. The `first` has
    /// what the group before the place still had to give.
    fn feed_silence(&mut self, frame: &ProgramFrame, first: bool) {
        if let Some(tail) = frame.tail().filter(|_| first) {
            return self.feed_group(tail, None);
        }
        let zeros = vec![0.0; frame.samples()];
        self.frame(&vec![zeros.as_slice(); self.chans.len()], None);
    }

    fn flush_rows(&mut self, core_samples: u64, rows_written: u64) -> usize {
        self.flush();
        let remaining = core_samples
            .saturating_sub(DECODER_DELAY as u64)
            .saturating_sub(rows_written) as usize;
        // A direct core channel can end before the synthesis tail.
        for q in &mut self.queues {
            while q.len() < remaining {
                q.push_back(0.0);
            }
        }
        remaining
    }
}

/// What the skip fields of one substream carried for the object path.
#[derive(Debug, Default)]
pub(crate) struct FramePayloads {
    /// Every Object Audio Metadata payload that parsed, with its sample offset.
    pub(crate) oamd: Vec<Payload>,
    /// The JOC payload, when one parsed.
    pub(crate) joc: Option<Joc>,
    /// How many JOC payloads there are, and the counters of those that parsed.
    pub(crate) joc_seq: JocSeq,
    /// Payloads that would not parse.
    errors: u64,
    /// JOC payloads that parsed but whose declared size is not what their
    /// syntax consumed.
    joc_size_mismatches: u64,
    /// The first JOC payload is one of those. Its fields were read from the
    /// wrong bits, or the bits after them are not what they say: it is not
    /// used, and the matrices of the frame before hold.
    joc_refused: bool,
    /// The header of a JOC payload whose `joc_ext_config_idx` is reserved
    /// (TS 103 420 table 49): the payload was read through and refused, so its
    /// matrices are not used, and the header is all that is known of it.
    joc_reserved: Option<JocHeader>,
    /// Every JOC payload with a reserved `joc_ext_config_idx`, and that of
    /// the first of them.
    joc_reserved_ext: u64,
    first_reserved: Option<u8>,
    /// The skip fields held no EMDF container that opens, so whatever metadata
    /// the frame carried is lost; `verify` counts the same frame.
    container_failed: bool,
    /// Sync words that stand where a container does, beside one that opens,
    /// and open nothing.
    broken_containers: u64,
}

impl FramePayloads {
    pub(crate) fn joc_header(&self) -> Option<JocHeader> {
        self.joc.as_ref().map(Joc::header).or(self.joc_reserved)
    }

    pub(crate) fn wait_for_programme(&self, frame: &ProgramFrame, leading: bool) -> bool {
        frame.metadata_part().decoded.crc_concealed
            || self.joc_refused
            || ((frame.unresolved_crc || leading)
                && (self.oamd.is_empty() || self.joc_header().is_none()))
    }
}

fn programme_payloads(frame: &ProgramFrame, sparse: SparseReading) -> FramePayloads {
    frame_payloads(
        frame.metadata_skip_fields(),
        sparse,
        !frame.unresolved_crc && declares_joc(&frame.metadata_part().decoded),
    )
}

/// The sequence counters of the JOC payloads of a frame group, and the header
/// of the one that is used.
pub(crate) type JocPlace = (JocSeq, Option<JocHeader>);

/// The [`JocPlace`] of the skip fields of a frame group, as its decode reads
/// it.
pub(crate) fn joc_place(skip_fields: &[Vec<u8>]) -> JocPlace {
    let payloads = frame_payloads(skip_fields, SparseReading::Measured, false);
    (payloads.joc_seq, payloads.joc_header())
}

/// [`joc_place`] without a look at the matrices, for every group of a
/// stream. It is another one only where a payload does not read to its end, is
/// not as long as it says or has a reserved extension.
pub(crate) fn joc_place_at_a_glance(skip_fields: &[Vec<u8>]) -> JocPlace {
    let data = container::joined(skip_fields);
    let mut seq = JocSeq::default();
    let mut used = None;
    for (c, _) in container::candidates(&data).filter_map(|(_, candidate)| candidate.ok()) {
        for p in c.payloads.iter().filter(|p| p.id == PAYLOAD_ID_JOC) {
            seq.payloads += 1;
            let Ok((header, count)) = JocHeader::parse_with_count(&p.data) else {
                continue;
            };
            used.get_or_insert(header);
            seq.add(count);
        }
    }
    (seq, used)
}

/// Extracts the OAMD and JOC payloads of one substream's skip fields.
///
/// Which substream is [`ProgramFrame::metadata_part`]: the last dependent one
/// when the programme has any, else the independent one (TS 103 420 clause
/// 8.2).
fn frame_payloads(
    skip_fields: &[Vec<u8>],
    sparse: SparseReading,
    declares_emdf: bool,
) -> FramePayloads {
    let mut out = FramePayloads::default();
    let total: usize = skip_fields.iter().map(Vec::len).sum();
    if total == 0 {
        // The substream declares a JOC extension, so this frame carried a
        // container and it is gone: the matrices of the frame before hold, and
        // the delivery says so. Returning silently was R7F1.
        out.container_failed = declares_emdf;
        return out;
    }
    let data = container::joined(skip_fields);
    let mut opened = false;
    let mut ordinal = 0;
    let (mut end, mut broken) = (0, 0);
    for (place, candidate) in container::candidates(&data) {
        // a sync word that opens nothing is no container, as `verify` reads it
        let Ok((c, declared)) = candidate else {
            broken += u64::from(stands_after(&data, end, place));
            continue;
        };
        // the length counts neither the sync word nor itself
        end = place + declared + 4;
        opened = true;
        for p in &c.payloads {
            if p.id == PAYLOAD_ID_OAMD {
                match Oamd::parse(&p.data) {
                    Ok(oamd) => out.oamd.push(Payload {
                        ordinal,
                        oamd,
                        offset: p.config.sample_offset.unwrap_or(0),
                    }),
                    Err(_) => out.errors += 1,
                }
                ordinal += 1;
            } else if p.id == PAYLOAD_ID_JOC {
                // a frame carries one (TS 103 420, table 55); of more, the
                // first is used, and the others are only checked
                let first = out.joc.is_none() && out.joc_reserved.is_none() && !out.joc_refused;
                out.joc_seq.payloads += 1;
                match Joc::parse(&p.data, sparse) {
                    // the check verify and the PCM path make
                    Ok(j) if !j.size_ok(p.data.len()) => {
                        out.joc_size_mismatches += 1;
                        out.joc_refused |= first;
                    }
                    Ok(j) => {
                        out.joc_seq.add(j.seq_count);
                        if first {
                            out.joc = Some(j);
                        }
                    }
                    // read through and refused, so the header is intact
                    Err(JocError::ExtConfig(_)) => match JocHeader::parse(&p.data) {
                        Ok(h) => {
                            out.joc_reserved_ext += 1;
                            out.first_reserved.get_or_insert(h.ext_config);
                            if first {
                                out.joc_reserved = Some(h);
                            }
                        }
                        Err(_) => out.errors += 1,
                    },
                    Err(_) => out.errors += 1,
                }
            }
        }
    }
    out.container_failed = !opened;
    out.broken_containers = if opened { broken } else { 0 };
    out
}

/// What the object decode counted that bears on its verdict.
#[derive(Debug, Default)]
struct Tally {
    decode_errors: u64,
    crc_failures: u64,
    crc_concealed: u64,
    /// Syncframes concealed because their own header does not read.
    headers_lost: u64,
    /// Frames that end inside their own tail. Out of spec, and decoded to the
    /// audio FFmpeg, Dolby and oadec agree on, so they are printed and are not
    /// a fault of the delivery (`docs/exit-codes.md`); `verify` still calls the
    /// file non-conformant.
    tail_overruns: u64,
    /// The frame group the first of them is in.
    first_tail: Option<u64>,
    sync_errors: u64,
    skipped: u64,
    payload_errors: u64,
    /// JOC payloads that parsed but declared a size their syntax did not fill.
    joc_size_mismatches: u64,
    /// JOC payloads whose `joc_ext_config_idx` is reserved, none of them used;
    /// the matrices of the previous frame were held in the place of one that
    /// was the first of its frame.
    joc_reserved_ext: u64,
    /// Frames whose skip fields held no EMDF container that opens; the matrices
    /// of the previous frame were held in their place.
    container_errors: u64,
    first_error: Option<String>,
    /// Where the sampling frequency changed. The rest of the stream is not
    /// decoded, as a TrueHD decode ends at a configuration change
    /// ([`crate::decode::ConfigStop`]): a DAMF set, an ADM file and a render
    /// have one frequency, and a binaural render goes through responses of
    /// one.
    rate_stop: Option<RateStop>,
    /// Where the objects end or are others, and why no output of one layout
    /// goes on there: the group before which it ends.
    layout_stop: Option<(u64, Stop)>,
    /// Frames without the JOC payload the programme carries; the matrices of
    /// the previous frame were held.
    joc_missing: u64,
    /// EMDF containers that did not open beside one that did.
    broken_containers: u64,
    /// Where the sequence counter shows that frame groups are missing.
    missing: MissingList,
    /// Frame groups of channels alone before the first objects of an output
    /// that has no place for them.
    silenced: u64,
    /// Of the groups the decoder counts as of other channels than the first,
    /// those known to be heard whole ([`Self::channels_of`]), or that no
    /// output is of.
    followed: u64,
    /// What is said of the first group that is not heard whole, or of the
    /// first substream lost inside a part.
    first_change: Option<String>,
    /// Groups it does not count so and that are not known to be heard whole.
    cut: u64,
    /// Of the substreams the decoder counts as stalled, those whose last frame
    /// is in the group just taken ([`ProgramFrame::departed_substreams`]).
    leaving: u64,
    /// And those that left where a part ends ([`Self::parts_at`]).
    departed: u64,
    /// What is said of the first of [`Self::leaving`].
    departure: Option<String>,
    /// A render has begun with channels, before objects that were found ahead
    /// and have not come yet.
    awaits: bool,
}

impl Tally {
    /// Counts a group of an output made of `chans` by its channels, where they
    /// are not all heard (`whole`) or not those of the group before
    /// (`goes_on`): once either way.
    fn channels_of(
        &mut self,
        frame: &ProgramFrame,
        chans: &[ChannelLoc],
        whole: bool,
        goes_on: bool,
    ) {
        let heard_whole = whole && goes_on;
        if frame.layout_changed {
            self.followed += u64::from(heard_whole);
        } else {
            self.cut += u64::from(!heard_whole);
        }
        if !heard_whole && self.first_change.is_none() {
            let (group, own) = (frame.index, own_channels(frame));
            let names = |of: &[ChannelLoc]| of.iter().map(|c| c.name()).collect::<Vec<_>>();
            self.first_change = Some(if frame.layout_changed {
                layout_change_message(group, &frame.layout.channels, &own)
            } else if whole {
                format!("group {group}: the channels changed to {:?}", names(&own))
            } else {
                format!(
                    "group {group}: not all of the channels {:?} are heard in an output made of {:?}",
                    names(&own),
                    names(chans)
                )
            });
        }
    }

    /// Takes the next group, which has the last frames of `leaving`
    /// substreams, and whether a part `ends` before it: the substreams that
    /// left with the group before it left with their part then, and were lost
    /// inside it where not.
    fn parts_at(&mut self, ends: bool, leaving: u32) {
        let left = std::mem::replace(&mut self.leaving, leaving.into());
        self.departed += if ends { left } else { 0 };
        let said = self.departure.take().filter(|_| !ends);
        self.first_change = self.first_change.take().or(said);
    }

    /// [`Self::parts_at`] of `frame`, and of the groups left out before it.
    fn group_at(&mut self, ends: bool, frame: &ProgramFrame) {
        if frame.groups_left_out > 0 {
            // the group before this one is one that was left out
            self.parts_at(false, frame.departed_left_out);
            self.departure.clone_from(&frame.departure_left_out);
        }
        self.parts_at(ends, frame.departed_substreams);
        self.departure.clone_from(&frame.departure);
    }

    /// The changes of channels and the lost substreams that are faults.
    fn changes(&self, stats: &oadec_eac3::ProgramStats) -> [u64; 2] {
        [
            stats.layout_changes.saturating_sub(self.followed) + self.cut,
            stats.stalled_substreams.saturating_sub(self.departed),
        ]
    }

    /// The first problem of the programme assembly that the verdict rests on:
    /// a change of channels is one only where not all of them are heard, and a
    /// substream that ends only inside a part. Where some of either are none,
    /// a problem of another kind is named before one that is.
    fn first_of<'a>(&'a self, stats: &'a oadec_eac3::ProgramStats) -> Option<&'a str> {
        let (first, change) = (&stats.first_error, &self.first_change);
        let told = if self.followed == 0 && self.departed == 0 {
            first.as_ref().or(change.as_ref())
        } else {
            let other = stats.first_error_beside_changes.as_ref();
            // a change the output did not come to is the decoder's alone
            let unseen = first.as_ref().filter(|_| self.changes(stats) != [0, 0]);
            other.or(change.as_ref()).or(unseen)
        };
        told.map(String::as_str)
    }

    /// The verdict of the object decode, from what it counted, what the
    /// programme assembly found and what the writers could not carry.
    fn findings(&self, stats: &oadec_eac3::ProgramStats, losses: &LossLedger) -> Findings {
        let mut f = Findings::default();
        let [changes, lost] = self.changes(stats);
        f.note_losses(losses);
        f.note(self.decode_errors, "frames failed to decode");
        f.note(self.crc_failures, "CRC failures");
        f.note(
            self.crc_concealed,
            "E-AC-3 syncframes concealed after CRC failure",
        );
        f.note(self.headers_lost, crate::eac3::HEADERS_LOST);
        f.note(stats.silence_left_out, crate::eac3::SILENCE_LEFT_OUT);
        f.note(self.sync_errors, "sync errors");
        f.note(self.skipped, "bytes skipped");
        f.note(self.payload_errors, "metadata payload errors");
        f.note(
            self.joc_size_mismatches,
            "JOC payloads whose declared size was wrong",
        );
        f.note(
            self.joc_reserved_ext,
            "JOC payloads with a reserved joc_ext_config_idx, not used",
        );
        f.note(
            self.container_errors,
            "frames whose EMDF container did not open, matrices held from the previous frame",
        );
        f.note(
            stats.dependent_dropped,
            "dependent substream frames dropped",
        );
        f.note(
            stats.orphan_dependents,
            "dependent frames with no independent substream",
        );
        f.note(stats.location_errors, "unreadable channel maps");
        f.note(changes, "mid-stream channel layout changes");
        f.note(self.silenced, SILENCED);
        f.note(
            stats.duplicate_substream_frames,
            "substream frames repeated within one group",
        );
        // a programme of other substreams can follow where a part ends, and
        // one that leaves there with all its frames given takes nothing from
        // an output
        f.note(
            lost,
            "substreams flushed after they stopped supplying frames",
        );
        f.note(
            stats.missing_substream_frames,
            "substream frames that never came out of their decoder",
        );
        if self.rate_stop.is_some() {
            f.note(
                1,
                "mid-stream configuration change (the sampling frequency); the output ends there",
            );
        }
        if let Some((_, stop)) = &self.layout_stop {
            let what = match stop {
                Stop::Layout(_) => {
                    "mid-stream configuration change (the JOC layout); the output ends there"
                }
                Stop::Programme(_) => {
                    "mid-stream configuration change (the object programme); the output ends there"
                }
                Stop::Ends(_) => {
                    "mid-stream configuration change (the JOC objects end); the output ends there"
                }
                Stop::Channels(_) => {
                    "mid-stream configuration change (the channels before the JOC objects); the \
                     output ends there"
                }
                Stop::Others(_) => {
                    "mid-stream configuration change (the JOC objects are not those the stream \
                     had when it was read ahead); the output ends there"
                }
            };
            f.note(1, what);
        }
        f.note(
            u64::from(self.awaits && self.layout_stop.is_none() && self.rate_stop.is_none()),
            "stream without the JOC objects it had when it was read ahead",
        );
        f.note(self.joc_missing, crate::eac3::JOC_MISSING);
        f.note(self.broken_containers, crate::eac3::BROKEN_CONTAINERS);
        f.note(self.missing.filled(), "gaps filled with silence");
        f.first_problem(self.first_error.as_deref().or_else(|| self.first_of(stats)));
        self.missing.tell(&mut f);
        f
    }
}

/// The programme of a stream does not carry every channel its JOC downmix
/// configuration needs (TS 103 420 table 47).
///
/// Raised by the object decode in place of the bare message it used to give,
/// so that what is missing is named in the words of table 47 and a caller can
/// tell this refusal from any other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDownmix {
    /// `joc_dmx_config_idx`.
    pub dmx_config: u8,
    /// The table 47 names of the downmix channels no programme channel feeds,
    /// in table order (`"Lb"`, `"Tfl"`, ...).
    pub missing: Vec<&'static str>,
    /// The programme channels as coded, by their TS 102 366 names.
    pub channels: Vec<&'static str>,
}

impl fmt::Display for MissingDownmix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "JOC downmix configuration {} needs {}, which the programme channels {:?} do not carry",
            self.dmx_config,
            self.missing.join(", "),
            self.channels
        )
    }
}

impl std::error::Error for MissingDownmix {}

/// The JOC objects of an E-AC-3 stream as samples, decoded the way the object
/// output decodes them but held in memory and without Object Audio Metadata:
/// every object the payload carries, in payload order, and the LFE beside
/// them. What the tests of the downmix configurations read; it writes nothing
/// and changes nothing the DAMF and ADM outputs write.
#[derive(Debug, Clone)]
pub struct JocPcm {
    /// Sample rate.
    pub rate: u32,
    /// `joc_dmx_config_idx` of the first payload.
    pub dmx_config: u8,
    /// The programme channels as coded.
    pub channels: Vec<ChannelLoc>,
    /// The programme channel each JOC downmix input is taken from, in the
    /// order of table 47.
    pub inputs: Vec<usize>,
    /// The core decode of every programme channel, the first
    /// [`DECODER_DELAY`] samples dropped and no clip gain applied: what the
    /// objects are made of.
    pub core: Vec<Vec<f64>>,
    /// Every JOC object, aligned with `core` sample for sample by the delays
    /// the decode drops (`object_delay`).
    pub objects: Vec<Vec<f64>>,
    /// The LFE as the object programme carries it (clip gain applied), when
    /// the core has one.
    pub lfe: Option<Vec<f64>>,
    /// Samples dropped at the head of every object: [`DECODER_DELAY`], the
    /// analysis and synthesis banks and the hold of the low-band operator.
    pub object_delay: usize,
    /// Frame groups decoded.
    pub frames: u64,
    /// Frames whose sequence counter said the stream was spliced.
    pub splices: u64,
    /// Frames whose sequence counter did not follow the previous one and did
    /// not say so with a zero: counted, not acted on.
    pub seq_gaps: u64,
}

/// Decodes the JOC objects of an E-AC-3 stream into memory with the pipeline
/// of [`fn@write`], taking every object the first payload declares and no
/// programme from metadata.
///
/// # Errors
/// What [`fn@write`] refuses, and [`MissingDownmix`] (as the error's source)
/// when the programme does not carry the downmix.
pub fn joc_pcm(source: &crate::source::Source, opts: &Options) -> Result<JocPcm> {
    joc_pcm_with(source, opts, TapOptions::default(), None)
}

/// The programme the object paths decode: programme 0, its channels as its
/// first group has them, and the fill of a hybrid-transform coupling channel
/// `opts` asks for.
fn core_config(opts: &Options) -> oadec_eac3::ProgramConfig {
    oadec_eac3::ProgramConfig {
        aht_coupling_fill: opts.aht_coupling_fill,
        ..oadec_eac3::ProgramConfig::default()
    }
}

/// The damage of a frame group whose payloads are not as they should be.
const BAD_PAYLOAD: &str = "invalid EMDF, OAMD or JOC payload";
/// The groups a stream has before its first objects where nothing plays them.
const SILENCED: &str =
    "frame groups of channels alone before the first JOC objects, silence in their place";

/// The object reader's state for one programme, using the same reconstruction
/// pipeline and output delay as the file writer.
pub(crate) struct JocStream {
    decoder: ProgramDecoder,
    compat: JocCompat,
    programme: Option<JocProgramme>,
    core_samples: u64,
    last_group: Option<u64>,
    gaps: VecDeque<Skipped>,
    /// Where the last independent syncframe began.
    independent: u64,
    rate: Rate,
    policy: OnCrcError,
    /// What the decoder before the sampling frequency last changed had
    /// numbered, and its orphans and repeated frames; and whether the group
    /// that comes next is the first after the change.
    groups_before: u64,
    counted_before: (u64, u64),
    /// Of the silence the decoder has left out, the samples told.
    silence_told: u64,
    rate_changed: bool,
    fade_start: Option<u64>,
    /// Groups of channels alone before the delivery opens, which it has as
    /// silence.
    silenced: u64,
    rows: Vec<i32>,
    joc_counter: JocCounter,
    watch: JocWatch,
    /// The stream begins with channels alone that are played, and the objects
    /// behind them, until the delivery opens with both.
    begins_alone: bool,
    first: Option<Box<First>>,
    /// A group has had what an output of objects can open with.
    began: bool,
    heard: Heard,
}

/// Bytes skipped and not yet told.
struct Skipped {
    gap: Ac3Gap,
    /// Where they are those of a syncframe whose header does not read, the
    /// offset of its group, with which they are told.
    group: Option<u64>,
}

struct JocProgramme {
    pipeline: Pipeline,
}

impl JocStream {
    pub(crate) fn new(options: &ObjectStreamOptions) -> Self {
        let policy = options.on_crc_error.unwrap_or_default();
        Self {
            decoder: Self::new_decoder(policy, Some(SilenceAllowance::new(false))),
            compat: options.joc_compat,
            programme: None,
            core_samples: 0,
            last_group: None,
            gaps: VecDeque::new(),
            independent: 0,
            rate: Rate::default(),
            policy,
            groups_before: 0,
            counted_before: (0, 0),
            silence_told: 0,
            rate_changed: false,
            fade_start: None,
            silenced: 0,
            rows: Vec::new(),
            joc_counter: JocCounter::default(),
            watch: JocWatch::new(false),
            begins_alone: false,
            first: None,
            began: false,
            heard: Heard::default(),
        }
    }

    /// The stream, of which nothing was taken yet, begins with channels alone,
    /// before the objects `first`: they are played, each in a column of its
    /// own.
    fn begins_alone(&mut self, first: Box<First>) {
        self.watch = JocWatch::new(true);
        self.watch.behind_channels(Some(first.found()));
        self.begins_alone = true;
        self.first = Some(first);
    }

    fn new_decoder(policy: OnCrcError, silence: Option<SilenceAllowance>) -> ProgramDecoder {
        let defaults = Options::default();
        ProgramDecoder::with_config(defaults.core, core_config(&defaults))
            .with_crc_policy(policy)
            .with_silence_allowance(silence)
    }

    pub(crate) fn take(
        &mut self,
        input: &oadec_eac3::FrameInput<'_>,
        out: &mut Delivery<'_>,
    ) -> Result<()> {
        if input.header().stream_type != oadec_eac3::StreamType::Dependent {
            self.independent = input.offset();
        }
        if self.rate.left_at(&self.decoder, input).is_some() {
            // the groups of the frequency that ends here are what they are
            // where the stream ends with them
            self.decoder.finish()?;
            self.groups(out)?;
            self.counted_before = self.counted();
            self.tell_silence(out)?;
            self.groups_before = self.last_group.map_or(0, |unit| unit + 1);
            self.decoder = Self::new_decoder(self.policy, self.decoder.silence_allowance());
            self.rate_changed = true;
            self.joc_counter = JocCounter::default();
        }
        self.decoder.push_input(input)?;
        self.groups(out)
    }

    /// The orphans and the repeated frames of the stream so far.
    fn counted(&self) -> (u64, u64) {
        let (orphans, repeated) = self.counted_before;
        let stats = self.decoder.stats();
        (
            orphans + stats.orphan_dependents,
            repeated + stats.duplicate_substream_frames,
        )
    }

    fn groups(&mut self, out: &mut Delivery<'_>) -> Result<()> {
        while let Some(mut frame) = self.decoder.pop() {
            frame.index += self.groups_before;
            self.group(&frame, out)?;
            self.last_group = Some(frame.index);
        }
        Ok(())
    }

    /// Tells the silence left out before `frame`, as a finding of its: behind
    /// the samples of the group before it.
    fn tell_left_out(&mut self, frame: &ProgramFrame, out: &mut Delivery<'_>) -> Result<()> {
        let samples = frame.silence_left_out;
        self.silence_told += samples;
        out.damaged(frame.index, samples, crate::eac3::SILENCE_LEFT_OUT)
    }

    /// Hands out the samples still held of the decoder, which has ended, and
    /// tells the silence it left out after its last group.
    fn tell_silence(&mut self, out: &mut Delivery<'_>) -> Result<()> {
        self.flush(out)?;
        let told = std::mem::take(&mut self.silence_told);
        let untold = self.decoder.stats().silence_left_out - told;
        let unit = self.last_group.map_or(0, |unit| unit + 1);
        out.damaged(unit, untold, crate::eac3::SILENCE_LEFT_OUT)
    }

    pub(crate) fn gap(&mut self, gap: Ac3Gap) {
        if gap.bytes == 0 {
            return;
        }
        // Only waiting group starts can separate queued gaps. Byte ranges
        // skipped before the same group share one finding.
        if let Some(previous) = self.gaps.back_mut()
            && previous.group.is_none()
            && !self.decoder.buffered_group_after(previous.gap.offset)
        {
            previous.gap.bytes += gap.bytes;
        } else {
            self.gaps.push_back(Skipped { gap, group: None });
        }
    }

    /// A syncframe whose header does not read: its bytes are skipped, and it
    /// has its place in its group.
    pub(crate) fn lost(
        &mut self,
        input: &oadec_eac3::FrameInput<'_>,
        out: &mut Delivery<'_>,
    ) -> Result<()> {
        let gap = Ac3Gap {
            offset: input.offset(),
            sync_error: true,
            bytes: input.bytes().len() as u64,
        };
        let group = match input.header().stream_type {
            oadec_eac3::StreamType::Dependent => self.independent,
            _ => gap.offset,
        };
        let group = Some(group);
        self.gaps.push_back(Skipped { gap, group });
        self.take(input, out)
    }

    /// Tells the bytes skipped before the group that begins at `start`, and
    /// those of its own frames. `lack` is what the sequence counter shows is
    /// missing before the group, in samples ([`JocCounter::frame`]), and `at`
    /// the sample the group begins at.
    fn tell_gaps(
        &mut self,
        unit: u64,
        at: u64,
        start: u64,
        mut lack: Option<Option<u32>>,
        out: &mut Delivery<'_>,
    ) -> Result<()> {
        let due = |skipped: &Skipped| skipped.gap.offset < start || skipped.group == Some(start);
        let (told, kept) = self.gaps.drain(..).partition(due);
        self.gaps = kept;
        for Skipped { gap, group } in told {
            // a syncframe whose header does not read has its place
            let samples = if group.is_none() { lack.take() } else { None };
            out.gap_at(at, unit, gap.offset, gap.bytes, samples.flatten())?;
        }
        if let Some(samples) = lack {
            out.gap_at(at, unit, start, 0, samples)?;
        }
        Ok(())
    }

    fn group(&mut self, frame: &ProgramFrame, out: &mut Delivery<'_>) -> Result<()> {
        let unit = frame.index;
        let rate = frame.core().header.sample_rate;
        let carrier = &frame.metadata_part().decoded;
        // where the carrier would not decode, `carrier` is another frame
        let undecoded = frame.undecoded_carrier_crc;
        let crc = if undecoded.is_none() && carrier.crc_concealed {
            CarrierCrc::Concealed
        } else if undecoded.unwrap_or(carrier.crc_ok) {
            CarrierCrc::Valid
        } else {
            CarrierCrc::Failed
        };
        let payloads = programme_payloads(frame, SparseReading::Measured);
        let (joc_group, change, stop) = self.watch.take(frame, &payloads);
        if change.is_some_and(JocChange::counts_anew) {
            self.joc_counter = JocCounter::default();
        }
        let lack = self
            .joc_counter
            .frame(frame, payloads.joc_seq)
            .map(|samples| samples.map(|n| n as u32));
        let header = payloads.joc_header();
        let metadata = payloads.oamd.first().map(|p| Program::from_oamd(&p.oamd));
        // channels alone before the first objects, or a group there that says
        // it has some
        let ahead = matches!(joc_group, JocGroup::Before | JocGroup::Channels);
        let seen = ahead.then(|| JocSeen::with(frame, &payloads));
        let channels = seen.as_ref().is_some_and(JocSeen::is_channels);
        let alone = self.begins_alone && channels;
        let behind_channels = self.silenced > 0 || self.begins_alone && self.programme.is_some();
        let unsaid = behind_channels
            && joc_group == JocGroup::Before
            && seen.is_some_and(|seen| seen.sound && seen.declares);
        // channels alone owe no container
        let container_failed = payloads.container_failed && !channels;
        let faults = payloads.errors
            + payloads.joc_size_mismatches
            + u64::from(container_failed || joc_group == JocGroup::Lost || unsaid)
            + payloads.broken_containers
            + payloads.joc_reserved_ext;
        // payloads no output could open with have begun no objects, and none
        // end behind them
        let ends = change == Some(JocChange::Ends) && self.began;
        self.began |= header.is_some() && metadata.is_some();
        let base = self.core_samples + frame.leading_silence;
        let rate_changed = std::mem::take(&mut self.rate_changed);
        if let Some(programme) = &self.programme {
            let relaid = if self.begins_alone {
                // the decoder is laid out for the channels before the objects
                !is_made_of(frame, &programme.pipeline.chans)
            } else {
                frame.layout_changed
            };
            let change = if rate_changed {
                Some(ObjectStopReason::SampleRate)
            } else {
                match stop {
                    Some(Stop::Ends(_)) => Some(ObjectStopReason::JocEnded),
                    // channels before the objects that have no column
                    Some(Stop::Channels(_)) => Some(ObjectStopReason::Columns),
                    Some(Stop::Layout(_) | Stop::Others(_)) => Some(ObjectStopReason::JocMapping),
                    _ if relaid && payloads.joc.is_some() => Some(ObjectStopReason::JocMapping),
                    Some(Stop::Programme(_)) => Some(ObjectStopReason::Columns),
                    // the channels would have their columns, but a delivery
                    // is of one part with objects
                    None if ends => Some(ObjectStopReason::JocEnded),
                    None => None,
                }
            };
            if let Some(reason) = change {
                self.flush(out)?;
                self.tell_left_out(frame, out)?;
                self.tell_gaps(unit, base, frame.offset, lack, out)?;
                out.finding(ObjectFinding::CarrierCrc { unit, status: crc })?;
                self.report_decoder(out);
                return out.stop(unit, frame.offset, reason);
            }
        }
        self.core_samples = base;
        self.tell_left_out(frame, out)?;
        self.tell_gaps(unit, base, frame.offset, lack, out)?;
        out.damaged(
            unit,
            frame.leading_crc_frames,
            "E-AC-3 CRC failures before a programme could be decoded",
        )?;
        if self.programme.is_none() {
            if self.begins_alone
                && let Some(stop) = stop
            {
                bail!("frame group {unit}: {stop}");
            }
            if !alone && payloads.wait_for_programme(frame, base > 0) {
                out.finding(ObjectFinding::CarrierCrc { unit, status: crc })?;
                tell_damage(frame, true, faults, out)?;
                self.silenced += u64::from(channels);
                self.core_samples += frame.samples() as u64;
                return Ok(());
            }
            let first = self.first.take().filter(|_| alone);
            let (header, metadata, chans) = match (&first, header.zip(metadata)) {
                (Some(first), _) => {
                    let metadata = Program::from_oamd(&first.oamd);
                    (first.header, metadata, &first.channels)
                }
                (None, Some((header, metadata))) => (header, metadata, &frame.layout.channels),
                (None, None) => {
                    tell_damage(frame, true, faults, out)?;
                    return Err(ObjectError::NoObjects.into());
                }
            };
            out.damaged(unit, self.silenced, SILENCED)?;
            let defaults = Options::default();
            let mut pipeline = Pipeline::new(
                &header,
                &metadata,
                chans,
                defaults.clip_gain,
                defaults.flat_quadrature,
                SteepReading::Measured,
                &defaults.joc,
                &mut io::sink(),
            )?;
            pipeline.share_synthesis = false;
            pipeline.set_compat(self.compat);
            let channels = if first.is_some() {
                pipeline.channels_begin()
            } else {
                Vec::new()
            };
            out.open(ObjectCodec::Eac3Joc, rate, metadata, &channels)?;
            self.programme = Some(JocProgramme { pipeline });
            self.fade_start = (base > 0).then_some(base);
        }
        let pl = &mut self.programme.as_mut().expect("programme opened").pipeline;
        match change {
            Some(JocChange::Starts) => pl.objects_begin(),
            Some(JocChange::Ends) if self.begins_alone => {
                let chans = pl.chans.clone();
                pl.objects_end(&chans);
            }
            _ => {}
        }
        let heard = if self.begins_alone {
            let (_, whole, goes_on) = self.heard.take(frame, &pl.chans, pl.flat);
            whole && goes_on
        } else {
            !frame.layout_changed
        };
        out.finding(ObjectFinding::CarrierCrc { unit, status: crc })?;
        tell_damage(frame, heard, faults, out)?;
        if pl.unplaced
            && let Some(at_sample) = (payloads.oamd.iter())
                .find_map(|p| first_place(base + u64::from(p.offset), &p.oamd, out.programme()))
        {
            pl.objects_placed(at_sample - (out.samples() - pl.taken));
            out.finding(ObjectFinding::ObjectsBegin { unit, at_sample })?;
        }
        out.metadata(unit, base, &payloads.oamd, Some(crc))?;

        let columns = pl.queues.len();
        while out.samples() < base && self.fade_start == Some(base) {
            let n = (base - out.samples()).min(1536) as usize;
            self.rows.clear();
            self.rows.resize(n * columns, 0);
            out.pcm(unit, &self.rows)?;
        }
        self.core_samples += frame.samples() as u64;
        pl.feed_group(frame, payloads.joc.as_ref());
        let n = pl.ready_rows();
        self.rows.clear();
        if n > 0 {
            let columns = pl.take_rows(n, &mut self.rows);
            fade_object_start(&mut self.rows, columns, out.samples(), self.fade_start);
        }
        out.pcm(unit, &self.rows)
    }

    fn flush(&mut self, out: &mut Delivery<'_>) -> Result<()> {
        if let Some(programme) = self.programme.as_mut() {
            let pl = &mut programme.pipeline;
            let n = pl.flush_rows(self.core_samples, out.samples());
            self.rows.clear();
            if n > 0 {
                let columns = pl.take_rows(n, &mut self.rows);
                fade_object_start(&mut self.rows, columns, out.samples(), self.fade_start);
            }
            out.pcm(
                self.last_group.expect("programme group delivered"),
                &self.rows,
            )?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, out: &mut Delivery<'_>) -> Result<()> {
        self.decoder.finish()?;
        self.groups(out)?;
        self.tell_silence(out)?;
        let unit = self.last_group.map_or(0, |unit| unit + 1);
        // the samples held are out: nothing is ahead of the delivery
        self.tell_gaps(unit, out.samples(), u64::MAX, None, out)?;
        self.report_decoder(out);
        Ok(())
    }

    fn report_decoder(&self, out: &mut Delivery<'_>) {
        let (orphans, repeated) = self.counted();
        out.joc_counters(
            orphans,
            repeated,
            self.programme.as_ref().map_or(0, |p| p.pipeline.seq_gaps),
        );
    }
}

/// Tells what is wrong with `frame` beside the checksum of its metadata
/// carrier: its substreams, its channels unless they were `heard`, and its
/// payloads, of which `faults` are not as they should be.
fn tell_damage(
    frame: &ProgramFrame,
    heard: bool,
    faults: u64,
    out: &mut Delivery<'_>,
) -> Result<()> {
    let unit = frame.index;
    let carrier = &frame.metadata_part().decoded;
    // where the carrier would not decode, `carrier` is another frame
    let undecoded = frame.undecoded_carrier_crc.is_some();
    let non_carrier_faults = frame
        .parts
        .iter()
        .filter(|part| {
            let decoded = &part.decoded;
            let other = undecoded || !std::ptr::eq(decoded, carrier);
            other && (!decoded.crc_ok || decoded.concealed)
        })
        .count();
    out.damaged(unit, non_carrier_faults as u64, "damaged E-AC-3 substream")?;
    out.damaged(
        unit,
        u64::from(frame.undecoded_dependents),
        "E-AC-3 dependent frame could not be decoded",
    )?;
    out.damaged(
        unit,
        u64::from(!heard),
        "E-AC-3 group did not carry the active channel layout",
    )?;
    out.damaged(
        unit,
        u64::from(!undecoded && carrier.concealed && !carrier.crc_concealed),
        "E-AC-3 carrier concealed",
    )?;
    out.damaged(
        unit,
        u64::from(frame.unresolved_crc),
        "E-AC-3 CRC failure without a substream identity",
    )?;
    out.damaged(unit, faults, BAD_PAYLOAD)
}

fn declares_joc(carrier: &oadec_eac3::Decoded) -> bool {
    // A concealed frame has no container to lose.
    !carrier.concealed && matches!(carrier.bsi.joc_extension(), Some((true, _)))
}

/// The body of [`joc_pcm`] and [`joc_pcm_tapped`].
fn joc_pcm_with(
    source: &crate::source::Source,
    opts: &Options,
    measure: TapOptions,
    mut tap: Option<&mut dyn JocTap>,
) -> Result<JocPcm> {
    let policy = opts.joc.on_crc_error.unwrap_or_default();
    let mut decoder = ProgramDecoder::with_config(opts.core, core_config(opts))
        .with_crc_policy(policy)
        .with_silence_allowance(Some(SilenceAllowance::new(false)));
    let mut pipeline: Option<Pipeline> = None;
    let mut channels: Vec<ChannelLoc> = Vec::new();
    let mut core: Vec<Vec<f64>> = Vec::new();
    let mut dmx_config = 0u8;
    let mut lfe_element = false;
    let mut rate = 48_000u32;
    let mut core_samples = 0usize;
    let mut leading_samples = 0usize;
    let mut leading_frames = 0;

    let sparse = if opts.sparse_as_printed {
        SparseReading::AsPrinted
    } else {
        SparseReading::Measured
    };
    // the objects behind the channels alone the stream begins with, where
    // those are asked for
    let (mut first, again) = if measure.leading_channels {
        first_behind_channels(source, policy, opts, sparse)?
    } else {
        (None, None)
    };
    let source = again.as_ref().unwrap_or(source);
    let begins_alone = first.is_some();
    let mut watch = JocWatch::new(begins_alone);
    watch.behind_channels(first.as_deref().map(First::found));
    let mut began = false;
    let mut over = false;
    let mut handle = |frame: &ProgramFrame| -> Result<()> {
        if over {
            return Ok(());
        }
        if pipeline.is_none() {
            rate = frame.core().header.sample_rate;
        }
        let carrier = &frame.metadata_part().decoded;
        let payloads = frame_payloads(
            frame.metadata_skip_fields(),
            sparse,
            begins_alone && !frame.unresolved_crc && declares_joc(carrier),
        );
        // the objects are of one layout, and end where it changes; the
        // channels behind them are not followed, whatever came before them
        let (_, change, stop) = watch.take(frame, &payloads);
        over = stop.is_some() || began && change == Some(JocChange::Ends);
        began |= payloads.joc_header().is_some() && !payloads.oamd.is_empty();
        if over {
            return Ok(());
        }
        core_samples += frame.leading_silence as usize;
        if pipeline.is_none() {
            let alone = first
                .take_if(|_| JocSeen::with(frame, &payloads).is_channels())
                .map(|first| (first.header, first.channels));
            let flat = alone.is_some();
            let own = || Some((payloads.joc_header()?, frame.layout.channels.clone()));
            let Some((header, made_of)) = alone.or_else(own) else {
                if carrier.crc_concealed
                    || frame.unresolved_crc
                    || payloads.joc_refused
                    || core_samples > 0
                {
                    leading_frames += 1;
                    core_samples += frame.samples();
                    return Ok(());
                }
                bail!("the first frame carries no JOC payload");
            };
            leading_samples = core_samples;
            channels = made_of;
            lfe_element = channels.contains(&ChannelLoc::Lfe);
            // every object the payload declares, and the LFE as a bed
            let program = Program {
                beds: if lfe_element {
                    vec![vec![BedChannel::LFE]]
                } else {
                    Vec::new()
                },
                isf_index: None,
                isf_objects: 0,
                dynamic_objects: header.num_objects,
            };
            pipeline = Some(Pipeline::new(
                &header,
                &program,
                &channels,
                opts.clip_gain,
                opts.flat_quadrature,
                if opts.steep_as_printed {
                    SteepReading::AsPrinted
                } else {
                    SteepReading::Measured
                },
                &opts.joc,
                &mut io::sink(),
            )?);
            dmx_config = header.dmx_config;
            core = vec![Vec::new(); channels.len()];
            let pl = pipeline.as_mut().expect("created above");
            pl.flat = flat;
            pl.reset_banks = measure.reset_banks;
            pl.joc.set_first_frame(measure.first_frame);
            pl.splice = measure.splice;
            pl.gap = measure.gap;
            pl.clip_gain_start = measure.clip_gain_start;
            if let Some(tap) = tap.as_mut() {
                tap.start(&TapStart {
                    rate,
                    dmx_config,
                    channels: header.num_channels,
                    objects: header.num_objects,
                    carry: pl.carry.clone(),
                    lag: pl.lag,
                    object_delay: DECODER_DELAY + DELAY + pl.low_delay,
                });
            }
        }
        let pl = pipeline.as_mut().expect("created above");
        match change {
            Some(JocChange::Starts) => pl.objects_begin(),
            // payloads that begin no objects have ended before the first
            Some(JocChange::Ends) if begins_alone => pl.flat = true,
            _ => {}
        }
        pl.feed_group_tapped(
            frame,
            payloads.joc.as_ref(),
            tap.as_mut().map(|t| &mut **t as &mut dyn JocTap),
            |pcm| {
                for (to, from) in core.iter_mut().zip(pcm) {
                    to.extend(from.iter().map(|&v| f64::from(v)));
                }
            },
        );
        core_samples += frame.samples();
        Ok(())
    };
    // the objects have one sampling frequency, and end where it changes
    let (mut said, mut ended) = (Rate::default(), false);
    for_each_cut(source, policy, |cut| {
        if let Cut::Frame(input) = cut {
            ended |= said.left_at(&decoder, &input).is_some();
            if ended {
                return Ok(());
            }
            decoder.push_input(&input)?;
            while let Some(frame) = decoder.pop() {
                handle(&frame)?;
            }
        }
        Ok(())
    })?;
    decoder.finish()?;
    while let Some(frame) = decoder.pop() {
        handle(&frame)?;
    }
    let _ = &mut handle;
    let Some(mut pl) = pipeline else {
        if leading_frames > 0 {
            bail!("the first frame carries no JOC payload and no usable JOC structure followed");
        }
        bail!("no decodable frames");
    };
    pl.flush_tapped(tap);
    // as long as the core less the decoder delay, as `write` makes it
    let target = core_samples.saturating_sub(DECODER_DELAY);
    let mut elements: Vec<Vec<f64>> = pl
        .queues
        .iter_mut()
        .map(|q| {
            let mut v: Vec<f64> = std::iter::repeat_n(0.0, leading_samples)
                .chain(q.drain(..))
                .collect();
            v.resize(target, 0.0);
            v
        })
        .collect();
    let lfe = lfe_element.then(|| elements.remove(0));
    for c in &mut core {
        let keep = DECODER_DELAY.min(c.len());
        c.splice(..keep, std::iter::repeat_n(0.0, leading_samples));
    }
    Ok(JocPcm {
        rate,
        dmx_config,
        channels,
        inputs: pl.joc_inputs.clone(),
        core,
        objects: elements,
        lfe,
        object_delay: DECODER_DELAY + DELAY + pl.low_delay,
        frames: pl.frames + leading_frames,
        splices: pl.splices,
        seq_gaps: pl.seq_gaps,
    })
}

/// [`joc_pcm`] with a [`JocTap`] reading every time slot of the object path:
/// the same decode, the same [`JocPcm`] to the byte, and the tap told what
/// each stage held (`TapSlot`). The tap is borrowed for the call and runs on
/// the decoding thread. With `TapOptions::default()` the objects are those of
/// [`joc_pcm`]; `measure` turns on what only a measurement asks for.
///
/// # Errors
/// What [`joc_pcm`] refuses.
pub fn joc_pcm_tapped(
    source: &crate::source::Source,
    opts: &Options,
    measure: TapOptions,
    tap: &mut dyn JocTap,
) -> Result<JocPcm> {
    joc_pcm_with(source, opts, measure, Some(tap))
}

/// What a decode of the objects of an E-AC-3 JOC stream wrote.
#[derive(Debug)]
pub struct Written {
    opts: Options,
    rate: u32,
    /// The last set, or the only one.
    sink: SinkSummary,
    elapsed: f64,
    payloads: u64,
    restatements: u64,
    out_of_order: u64,
    tally: Tally,
    frames_without_joc: u64,
    frames_without_oamd: u64,
    splices: u64,
    seq_gaps: u64,
    frames: u64,
    rows_written: u64,
    bytes: u64,
    losses: LossLedger,
    stats: oadec_eac3::ProgramStats,
    /// `--joc-compat`, for the loss report's `policy`.
    compat: JocCompat,
    /// Under `--on-layout-change split`, the sets before the last, whose
    /// summary is `sink` and whose losses are `losses`.
    earlier: Vec<SetDone>,
    /// Where each set lies in the stream.
    spans: Vec<Span>,
    /// Frame groups of channels alone that no output is of.
    outside: u64,
    /// What the loss report is not written over, where one is asked for.
    input: crate::output::OutputGuard,
    /// The track of a Matroska file the stream was read from.
    pub(crate) track: Option<crate::source::MkvTrack>,
}

impl Written {
    /// Machine-readable details of the output, before the integrity verdict.
    #[must_use]
    pub fn output_report(&self) -> serde_json::Value {
        let mut report = crate::damf::output_report(&self.opts, self.sets(), &self.all_losses());
        if self.opts.split {
            // each set is on a clock of its own
            for (k, span) in self.spans.iter().enumerate() {
                let set = &mut report["object_output"]["sets"][k];
                set["stream_start"] =
                    json!({"unit": span.group, "byte": span.byte, "sample": span.sample});
                if span.tail > 0 && self.opts.joc.low_fir.is_none() {
                    set["flushed_tail_samples"] = json!(span.tail);
                }
            }
        }
        report["units"] = serde_json::json!(self.frames);
        report["bytes"] = serde_json::json!(self.bytes);
        report["format"] = serde_json::json!("E-AC-3");
        if self.tally.crc_concealed > 0 {
            report["crc_concealed_syncframes"] = json!(self.tally.crc_concealed);
        }
        if self.stats.silence_left_out > 0 {
            report["silence_left_out_samples"] = json!(self.stats.silence_left_out);
        }
        report
    }

    fn target(&self) -> &'static str {
        crate::damf::target(&self.opts)
    }

    /// What each set wrote, in order: one, or more under
    /// `--on-layout-change split`.
    fn sets(&self) -> impl Iterator<Item = &SinkSummary> {
        self.earlier
            .iter()
            .map(|set| &set.summary)
            .chain([&self.sink])
    }

    /// What every set lost.
    fn all_losses(&self) -> LossLedger {
        let mut all = self.losses.clone();
        for set in &self.earlier {
            all.merge(&set.losses);
        }
        all
    }

    /// Says on stderr what was decoded and written, and what the output
    /// could not carry.
    pub fn print_summary(&self, err: &mut dyn Write) -> io::Result<()> {
        let (tally, rate, elapsed) = (&self.tally, self.rate, self.elapsed);
        let of = if self.opts.render.is_some() {
            "a render"
        } else {
            "one output"
        };
        if let Some((group, stop)) = &tally.layout_stop {
            writeln!(
                err,
                "stopped at frame group {group}: {stop}, which {of} cannot follow; {} samples \
                 written",
                self.rows_written
            )?;
        }
        if let Some(stop) = tally.rate_stop {
            writeln!(
                err,
                "stopped at frame group {}: the sampling frequency changed from {} Hz to {} Hz, \
                 which {of} cannot follow; {} samples written",
                stop.group, stop.from, stop.to, self.rows_written
            )?;
        }
        for (summary, span) in self.sets().zip(&self.spans) {
            let hz = f64::from(rate.max(1));
            writeln!(
                err,
                "{}: {} frames x {} channels ({}) in {}{}",
                crate::damf::output_name(&self.opts),
                summary.frames,
                summary.channels,
                format_duration(summary.frames as f64 / hz),
                summary.shown.display(),
                summary.note
            )?;
            crate::damf::print_said(summary, err)?;
            if self.opts.split && span.sample > 0 {
                writeln!(
                    err,
                    "the set begins at frame group {} (byte {}), sample {} of the stream ({})",
                    span.group,
                    span.byte,
                    span.sample,
                    format_duration(span.sample as f64 / hz)
                )?;
            }
            if let Some((group, byte, why)) = &span.ended {
                writeln!(err, "split at frame group {group} (byte {byte}): {why}")?;
            }
        }
        if self.opts.split && self.outside > 0 {
            writeln!(
                err,
                "{} frame groups of channels alone are in no set",
                self.outside
            )?;
        }
        crate::damf::note_non_profile(&self.opts, err)?;
        writeln!(
            err,
            "metadata: {} payloads, {} events ({} restating payloads, {} out-of-order events), {} payload errors; {} frames without JOC, {} without OAMD",
            self.payloads,
            self.sets().map(|set| set.events).sum::<u64>(),
            self.restatements,
            self.out_of_order,
            tally.payload_errors,
            self.frames_without_joc,
            self.frames_without_oamd
        )?;
        if self.splices > 0 || self.seq_gaps > 0 {
            writeln!(
                err,
                "splices: {} frames restarted the sequence counter, {} did not follow the previous one",
                self.splices, self.seq_gaps
            )?;
        }
        writeln!(
            err,
            "core: {} frames decoded, {} decode errors, {:.2} s ({:.0}x realtime)",
            self.frames,
            tally.decode_errors,
            elapsed,
            if elapsed > 0.0 {
                self.rows_written as f64 / f64::from(rate) / elapsed
            } else {
                0.0
            }
        )?;
        if let Some(group) = tally.first_tail {
            writeln!(
                err,
                "out of spec: {} frames ending inside the frame tail, the first in group {group}; decoded as FFmpeg and Dolby decode them, which is not an integrity fault (`oadec verify` reports it)",
                tally.tail_overruns
            )?;
        }
        crate::damf::print_losses(self.target(), &self.all_losses(), err)?;
        Ok(())
    }

    /// Writes the loss ledger as JSON where the options ask for it: of each
    /// set, under `--on-layout-change split`, to a file named as the set is
    /// (`losses.json`, `losses.002.json`), its samples counted from the start
    /// of the set.
    ///
    /// # Errors
    /// When a file cannot be written.
    pub fn write_loss_report(&self) -> Result<()> {
        let ledgers = self.earlier.iter().map(|set| &set.losses);
        let mut reports = Vec::new();
        let made = (ledgers.chain([&self.losses]).enumerate()).try_for_each(|(k, losses)| {
            let path = self.opts.loss_report.as_deref();
            let path = path.map(|path| crate::damf::set_path(path, k + 1));
            reports.extend(crate::damf::loss_report(
                self.target(),
                losses,
                path.as_deref(),
                &self.opts.joc.json(),
                compat_policy(self.compat).as_ref(),
                &self.input,
            )?);
            Ok(())
        });
        crate::damf::finish_loss_reports(made, reports)
    }

    /// Everything that was found wrong or lost.
    #[must_use]
    pub fn findings(&self) -> Findings {
        self.tally.findings(&self.stats, &self.all_losses())
    }

    /// Writes delivery findings using the checksum policy that produced the output.
    pub fn report_findings(&self, findings: &Findings, err: &mut dyn Write) -> io::Result<Verdict> {
        if self.tally.crc_concealed + self.tally.headers_lost > 0 {
            crate::eac3::report_concealment(findings, true, self.all_losses().declared_loss(), err)
        } else {
            findings.report(err)
        }
    }
}

/// Runs the object output for an E-AC-3 JOC stream; `base` is the output path
/// without extension. The objects follow [`JocCompat::default()`], unsaid,
/// as the command line's default does.
pub fn run(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    err: &mut dyn Write,
) -> Result<Verdict> {
    run_as(source, base, opts, JocCompat::default(), false, err)
}

/// [`run`], the JOC objects following `compat` (`--joc-compat`), which is
/// said on `err` ([`compat_line`]).
pub fn run_with(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    compat: JocCompat,
    err: &mut dyn Write,
) -> Result<Verdict> {
    run_as(source, base, opts, compat, true, err)
}

/// [`run_with`], saying the line of `compat` ([`compat_line`]) only where
/// `said`: a mode the command line was given is said, the default is not
/// (round 10).
pub fn run_as(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    compat: JocCompat,
    said: bool,
    err: &mut dyn Write,
) -> Result<Verdict> {
    let written = write_as(source, base, opts, compat, said, err)?;
    written.print_summary(err)?;
    written.write_loss_report()?;
    Ok(written.report_findings(&written.findings(), err)?)
}

/// What a stream without objects is refused with.
const NO_JOC: &str = "the first frame carries no JOC payload";

/// Where a set of the output lies in the stream.
#[derive(Debug)]
struct Span {
    /// Its first frame group, the byte that begins at, and the sample of the
    /// core.
    group: u64,
    byte: u64,
    sample: u64,
    /// See [`Pipeline::flushed_tail`].
    tail: u64,
    /// The frame group it ended before, the byte that begins at, and why: a
    /// set of `--on-layout-change split` with something behind it.
    ended: Option<(u64, u64, Stop)>,
}

/// What the pipelines of the sets came to.
#[derive(Debug, Default)]
struct Counted {
    rows: u64,
    frames: u64,
    splices: u64,
    seq_gaps: u64,
}

impl Counted {
    fn add(&mut self, pl: &Pipeline) {
        self.frames += pl.frames;
        self.splices += pl.splices;
        self.seq_gaps += pl.seq_gaps;
    }
}

/// Follows whether the groups of a programme are heard whole, by their
/// channels.
#[derive(Debug, Default)]
struct Heard {
    /// The channels of the group before, where that was channels alone.
    flat_before: Option<Vec<ChannelLoc>>,
}

impl Heard {
    /// Takes the next group of a programme made of `chans`, `flat` where it is
    /// channels alone. Says whether its substreams carry those channels,
    /// whether all it has is heard, and whether its channels are those of the
    /// group before.
    fn take(
        &mut self,
        frame: &ProgramFrame,
        chans: &[ChannelLoc],
        flat: bool,
    ) -> (bool, bool, bool) {
        let laid_out = frame.layout.channels == chans && !frame.layout_changed;
        let made_of = laid_out || is_made_of(frame, chans);
        let core = &frame.parts[0].locations;
        let whole = made_of
            || flat
                && frame.parts.len() == 1
                && frame.undecoded_dependents == 0
                && core.iter().all(|loc| chans.contains(loc));
        // a group that has lost a substream is not told from one of a
        // programme with fewer, but by the groups before it
        let carried = flat.then(|| own_channels(frame));
        let goes_on = match (&self.flat_before, &carried) {
            (Some(before), Some(now)) => are_the_same(before, now),
            _ => true,
        };
        self.flat_before = carried;
        (made_of, whole, goes_on)
    }
}

/// What an output, or a set of it, still has to come when its last frame group
/// has been taken.
struct LastRows<'a> {
    /// The samples of its core; the output is as long as those minus the
    /// decoder delay.
    samples: u64,
    /// The rows written so far.
    written: &'a mut u64,
    fade_start: Option<u64>,
    closed: &'a mut Counted,
    span: Option<&'a mut Span>,
}

impl LastRows<'_> {
    /// Puts the rows `pl` still has to give into `rows`, and says how many
    /// elements a row has.
    fn of(&mut self, pl: &mut Pipeline, rows: &mut Vec<i32>) -> usize {
        let n = pl.flush_rows(self.samples, *self.written);
        let elements = pl.take_rows(n, rows);
        fade_object_start(rows, elements, *self.written, self.fade_start);
        *self.written += n as u64;
        self.closed.add(pl);
        if let Some(span) = &mut self.span {
            span.tail = pl.flushed_tail();
        }
        elements
    }

    /// How long it is where no audio is written.
    fn without_audio(&self) -> u64 {
        self.samples.saturating_sub(DECODER_DELAY as u64)
    }
}

/// The sample at which `oamd`, a payload at sample `at`, first says where the
/// elements of `program` are; none where it does not.
fn first_place(at: u64, oamd: &Oamd, program: Option<&Program>) -> Option<u64> {
    let first = oamd.object_element()?.timing.blocks.first()?;
    let own = program.is_some_and(|program| program.is_of(&oamd.program));
    own.then(|| {
        crate::damf::payload_start(at, 0, oamd)
            + u64::from(first.block_offset_factor) * BLOCK_OFFSET_STEP
    })
}

/// Decodes the objects of an E-AC-3 JOC stream into a DAMF set or an ADM BWF
/// file at `base`, the output path without extension, and prints nothing.
/// What the decode has to say while it runs goes to `remarks`, a line at a
/// time. The objects follow [`JocCompat::default()`], unsaid, as the command
/// line's default does.
pub fn write(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    remarks: &mut dyn Write,
) -> Result<Written> {
    write_as(source, base, opts, JocCompat::default(), false, remarks)
}

/// [`fn@write`], the JOC objects following `compat` (`--joc-compat`): where the
/// first frame starts from, what a splice of the sequence counter does and
/// what a gap in it does. [`fn@write`] is [`write_as`] under the default mode,
/// unsaid; this says a mode other than [`JocCompat::Standard`] on `remarks`
/// ([`compat_line`]) once the first frame has passed its checks and the
/// objects have a pipeline, before the `program:` line.
pub fn write_with(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    compat: JocCompat,
    remarks: &mut dyn Write,
) -> Result<Written> {
    write_as(source, base, opts, compat, true, remarks)
}

/// [`write_with`], saying the line of `compat` ([`compat_line`]) only where
/// `said`. What the decode writes, the loss report's `policy` included, is
/// that of [`write_with`] either way.
pub fn write_as(
    source: &crate::source::Source,
    base: &Path,
    opts: &Options,
    compat: JocCompat,
    said: bool,
    remarks: &mut dyn Write,
) -> Result<Written> {
    crate::damf::check_metadata_options(opts)?;
    if opts.split && opts.render.is_some() {
        bail!(crate::damf::SPLIT_IS_OBJECTS);
    }
    // held until the output is written, so the input keeps its identity
    let input = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    let started = Instant::now();
    let dir = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // before the check, which asks for the directory of the loss report
    std::fs::create_dir_all(dir)?;
    crate::damf::check_object_output(&input, base, opts)?;
    let name = base
        .file_name()
        .and_then(|n| n.to_str())
        .context("output base name")?
        .to_string();
    if let Some(line) = opts.joc.line() {
        writeln!(remarks, "{line}")?;
    }
    if opts.threads.is_some() {
        writeln!(remarks, "{}", crate::api::THREADS_NOTHING_TO_DO)?;
    }
    // the stream's warp mode and trim configurations unless others were
    // asked for (round 10); only `--warp-mode stream` asked says when the
    // stream declares no mode, the output then being what it was before
    let asked_warp = opts.warp;
    let opts = &opts.with_stream_defaults();

    let mut core = opts.core;
    if opts.metadata_only {
        core.samples = false;
    }
    let policy = opts.joc.on_crc_error.unwrap_or_default();
    // the objects are followed twice: where the output ends is asked ahead of
    // the groups, on the thread that decodes them
    let sparse = if opts.sparse_as_printed {
        SparseReading::AsPrinted
    } else {
        SparseReading::Measured
    };
    let channels_play = opts.render.is_some();
    let refuse = |why: String| {
        let e = anyhow::Error::msg(why);
        if channels_play {
            e.context(crate::render::NO_OBJECTS)
        } else {
            e
        }
    };
    // Channels alone can come before the first objects. A render plays them
    // beside those; any other output is of the objects, and leaves the time of
    // the channels silent, or out where every part has a set of its own. Such
    // an output is not held up by a stream read as it arrives. One that can be
    // read again is looked into where its decode comes to channels alone.
    let opening = |begins: Begins| -> Result<Option<Box<First>>> {
        match begins {
            Begins::Alone => Err(refuse(NO_JOC.to_string())),
            Begins::Unknown => Err(refuse(format!(
                "{NO_JOC}, and no objects come in the first 64 MiB of a stream read as it \
                 arrives; the same stream given by its name is read up to them"
            ))),
            Begins::Before(first) => Ok(channels_play.then_some(first)),
            Begins::Otherwise => Ok(None),
        }
    };
    let (mut first, mut may_begin_alone) = (None, !channels_play && !source.is_at_hand());
    let mut again = None;
    if channels_play && source.is_once() {
        let (begins, whole) = look_ahead(source, policy, opts, sparse)?;
        first = opening(begins)?;
        // damage can fill all that is held, and channels alone come behind it:
        // nothing plays them, and they are told as those of a set are
        may_begin_alone = true;
        again = Some(whole);
    }
    let stream = again.as_ref().unwrap_or(source);
    let mut asking = Asking::new(source.is_at_hand());
    let beginning: Mutex<Option<Result<Begins>>> = Mutex::new(None);
    let mut decoder = ProgramDecoder::with_config(core, core_config(opts))
        .with_crc_policy(policy)
        .with_silence_allowance(Some(SilenceAllowance::new(false)))
        .keeping_seams(opts.fill_missing);
    let mut timeline = Timeline::new(opts.all_events);
    let mut sink: Option<Behind> = None;
    let mut pipeline: Option<Pipeline> = None;
    let mut program: Option<Program> = None;
    let mut core_samples: u64 = 0;
    let mut tally = Tally::default();
    let mut joc_counter = JocCounter::default();
    // what ends the output is asked of the one that is ahead
    let mut watch = JocWatch::new(channels_play).following(opts.split);
    let mut ahead = JocWatch::new(channels_play);
    ahead.behind_channels(first.as_deref().map(First::found));
    let mut frames_without_joc: u64 = 0;
    let mut frames_without_oamd: u64 = 0;
    let mut rate = 48_000u32;
    let mut rows_written: u64 = 0;
    let mut metadata_frames = 0;
    let mut leading_frames = 0;
    let mut told_of_others = false;
    let mut fade_start = None;
    // the channels the output is made of
    let mut chans: Vec<ChannelLoc> = Vec::new();
    let mut heard = Heard::default();
    // the output, or under split the sets of it, each on a clock of its own:
    // it begins at `origin`, the sample of the core of the group `begins_at`
    let mut sets = Sets::new(opts.all_events);
    let mut spans: Vec<Span> = Vec::new();
    let mut origin: u64 = 0;
    let mut begins_at: Option<(u64, u64)> = None;
    let mut closed = Counted::default();
    let mut outside: u64 = 0;
    let mut behind_channels = false;
    let mut begins_alone_at_all = false;
    // the rows of a frame, in a buffer every frame of the delivery uses
    let mut rows: Vec<i32> = Vec::new();

    let mut handle = |frame: &ProgramFrame, asked: Option<Option<Fill>>| -> Result<()> {
        core_samples += frame.leading_silence;
        let frame_index = frame.index;
        if program.is_none() {
            rate = frame.core().header.sample_rate;
        }
        for part in &frame.parts {
            let lost = part.decoded.header_lost;
            tally.crc_concealed += u64::from(part.decoded.crc_concealed && !lost);
            if !part.decoded.crc_ok && !lost {
                tally.crc_failures += 1;
                if tally.first_error.is_none() {
                    tally.first_error = Some(format!("group {frame_index}: CRC failure"));
                }
            }
            if part.decoded.tail_overrun {
                tally.tail_overruns += 1;
                tally.first_tail.get_or_insert(frame_index);
            }
        }
        let carrier = &frame.metadata_part().decoded;
        let payloads = programme_payloads(frame, sparse);
        if program.is_none()
            && let Some(begins) = beginning
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
        {
            let begins = begins?;
            may_begin_alone = matches!(begins, Begins::Before(_));
            first = opening(begins)?;
        }
        let (group, change, stop) = watch.take(frame, &payloads);
        tally.group_at(change.is_some() || stop.is_some(), frame);
        let seen = JocSeen::with(frame, &payloads);
        // channels alone before the first objects, or between two sets
        let alone = may_begin_alone && group == JocGroup::Before && seen.is_channels()
            || group == JocGroup::Channels && seen.is_channels();
        let unsaid = behind_channels && group == JocGroup::Before && seen.sound && seen.declares;
        behind_channels |= alone;
        begins_alone_at_all |= alone && frame_index == 0;
        let wait = alone || payloads.wait_for_programme(frame, core_samples > 0);
        let FramePayloads {
            oamd: oamds,
            joc,
            joc_seq,
            errors,
            joc_size_mismatches,
            joc_reserved,
            joc_reserved_ext,
            first_reserved,
            container_failed,
            joc_refused,
            broken_containers,
        } = payloads;
        // a frame of channels alone owes no container
        let container_failed = container_failed && group != JocGroup::Channels && !alone;
        let joc_lost = (group == JocGroup::Lost || unsaid) && !container_failed;
        tally.joc_missing += u64::from(joc_lost);
        tally.broken_containers += broken_containers;
        if tally.first_error.is_none() {
            let what = if joc_refused {
                "the JOC payload is not as long as it says; matrices held from the previous frame"
            } else if joc_lost {
                "no JOC payload in the EMDF container; matrices held from the previous frame"
            } else if broken_containers > 0 {
                "a second EMDF container in the skip fields does not open"
            } else {
                ""
            };
            if !what.is_empty() {
                tally.first_error = Some(format!("frame {frame_index}: {what}"));
            }
        }
        if change.is_some_and(JocChange::counts_anew) {
            joc_counter = JocCounter::default();
        }
        tally.payload_errors += errors;
        tally.joc_size_mismatches += joc_size_mismatches;
        if container_failed {
            tally.container_errors += 1;
            if tally.first_error.is_none() {
                tally.first_error = Some(format!(
                    "frame {frame_index}: no EMDF container in the skip fields opened; matrices held from the previous frame"
                ));
            }
        }
        // nothing after joc_data can be read, so such a payload is not used;
        // where it is the first of its frame, the matrices of the previous
        // frame hold
        tally.joc_reserved_ext += joc_reserved_ext;
        if let Some(ext_config) = first_reserved
            && tally.first_error.is_none()
        {
            let held = if joc_reserved.is_some() {
                "matrices held from the previous frame"
            } else {
                "the first JOC payload of the frame is used"
            };
            tally.first_error = Some(format!(
                "frame {frame_index}: joc_ext_config_idx {ext_config} is reserved; {held}"
            ));
        }
        if joc.is_none() && !carrier.crc_concealed {
            frames_without_joc += 1;
        }
        if oamds.is_empty() && !carrier.crc_concealed {
            frames_without_oamd += 1;
        }
        if let Some(Some(Fill::Filled(groups))) = asked
            && let Some((pl, w)) = pipeline.as_mut().zip(sink.as_mut())
        {
            for group in 0..groups {
                pl.feed_silence(frame, group == 0);
                let n = pl.ready_rows();
                let elements = pl.take_rows(n, &mut rows);
                fade_object_start(&mut rows, elements, rows_written, fade_start);
                w.write_frames(rows.chunks_exact(elements), elements);
                rows_written += n as u64;
                w.end_unit(remarks)?;
            }
        }
        if opts.split
            && let Some(stop) = stop
        {
            if let Some(mut w) = sink.take() {
                // the set ends with the group before this one, as a stream
                // that ends there does
                let mut last = LastRows {
                    samples: core_samples - origin,
                    written: &mut rows_written,
                    fade_start,
                    closed: &mut closed,
                    span: spans.last_mut(),
                };
                if let Some(mut pl) = pipeline.take() {
                    let elements = last.of(&mut pl, &mut rows);
                    w.write_frames(rows.chunks_exact(elements), elements);
                } else {
                    sets.metadata_frames = Some(last.without_audio());
                }
                if let Some(span) = spans.last_mut() {
                    span.ended = Some((frame_index, frame.offset, stop));
                }
                sets.close(w, frame_index, frame.offset, &mut timeline, remarks)?;
            }
            closed.rows += rows_written;
            (rows_written, fade_start, program) = (0, None, None);
            (origin, begins_at) = (core_samples, None);
        }
        // in the samples of the output, where a set that ended here is as long
        // as it was written
        if let Some(samples) = joc_counter.frame(frame, joc_seq) {
            let missing = Missing {
                byte_offset: frame.offset,
                sample: Some(closed.rows + core_samples - origin),
                samples,
                filled: false,
                unfilled: None,
                basis: MissingBasis::JocSequence,
            };
            tally.missing.push(fill::settled(missing, asked));
        }
        let (at_group, at_byte) = *begins_at.get_or_insert((frame_index, frame.offset));
        let frame_start = core_samples - origin;
        if let Some((pl, w)) = pipeline.as_mut().zip(sink.as_mut())
            && let Some(change) = change
        {
            match change {
                JocChange::Ends => {
                    let added = pl.objects_end(&chans);
                    if !added.is_empty() {
                        w.add_channels(added);
                    }
                    writeln!(
                        w.remarks(),
                        "frame group {frame_index}: {change}, each at its own loudspeaker"
                    )?;
                }
                JocChange::Starts | JocChange::Layout(..) => {
                    pl.objects_begin();
                    writeln!(w.remarks(), "frame group {frame_index}: {change}")?;
                }
            }
        }
        let has_objects = joc.is_some() || joc_reserved.is_some();
        tally.awaits &= !has_objects || oamds.is_empty();
        if program.is_none() {
            let begins_alone = alone && first.is_some();
            if wait && !begins_alone {
                leading_frames += 1;
                core_samples += frame.samples() as u64;
                if alone {
                    tally.silenced += u64::from(!opts.split);
                    outside += 1;
                }
                tally.followed += u64::from(alone && frame.layout_changed);
                if alone && opts.split {
                    // the next set begins behind the channels
                    (origin, begins_at) = (core_samples, None);
                }
                return Ok(());
            }
            let first = match first.take().filter(|_| begins_alone) {
                Some(first) => first,
                None => {
                    // A payload with a reserved extension still says what the
                    // downmix and the objects are, so a stream that starts
                    // with one decodes from the zero history of clause 6.6.5
                    // instead of not at all.
                    let Some(header) = joc.as_ref().map(Joc::header).or(joc_reserved) else {
                        return Err(refuse(NO_JOC.to_string()));
                    };
                    let Some(Payload { oamd: o, .. }) = oamds.first() else {
                        return Err(refuse(
                            "the first frame carries no Object Audio Metadata".to_string(),
                        ));
                    };
                    Box::new(First {
                        header,
                        clip_gain: joc.as_ref().map(|j| j.clipgain),
                        oamd: o.clone(),
                        channels: own_channels(frame),
                    })
                }
            };
            chans.clone_from(&first.channels);
            let (header, o) = (first.header, &first.oamd);
            sets.opened += 1;
            let later = sets.opened > 1;
            let set_name = sets.name(&name);
            if later {
                crate::damf::check_object_files(&input, &dir.join(&set_name), opts)?;
                let report = opts.loss_report.as_deref();
                let report = report.map(|path| crate::damf::set_path(path, sets.opened));
                crate::damf::check_loss_report(&input, report.as_deref())?;
            }
            // what a set after the first says is under its name
            let mut said_of_it = Vec::new();
            let out: &mut dyn Write = if later {
                &mut said_of_it
            } else {
                &mut *remarks
            };
            let p = Program::from_oamd(o);
            if opts.metadata_only {
                Pipeline::routing(&header, &p, &chans, out)?;
            } else {
                pipeline = Some(Pipeline::new(
                    &header,
                    &p,
                    &chans,
                    opts.clip_gain,
                    opts.flat_quadrature,
                    if opts.steep_as_printed {
                        SteepReading::AsPrinted
                    } else {
                        SteepReading::Measured
                    },
                    &opts.joc,
                    out,
                )?);
            }
            if let Some(pl) = pipeline.as_mut() {
                pl.set_compat(compat);
            }
            if asked_warp == Some(Warp::Stream) && declared_warp(o).is_none() {
                note_no_warp_mode_for(
                    opts,
                    if later {
                        "the first payload of this set declares no warp mode"
                    } else {
                        "the first payload of this stream declares no warp mode"
                    },
                    out,
                )?;
            }
            // written on a thread of its own, a batch of frames at a time
            sink = Some(Behind::start(
                open_sink_for(
                    dir,
                    &set_name,
                    &p,
                    rate,
                    opts,
                    Some(o),
                    &mut timeline,
                    &input,
                )
                .inspect_err(|e| sets.failed |= crate::damf::is_failed_write(e))?,
                FRAMES_PER_BATCH,
            ));
            // said once the first frame has given the objects a pipeline and
            // the output is open: a run refused before that never ran the mode
            let said = said && !opts.metadata_only && !later;
            if let Some(line) = compat_line(compat).filter(|_| said) {
                writeln!(out, "{line}")?;
            }
            let clip = match first.clip_gain {
                Some(clip_gain) => format!(
                    "clip gain {clip_gain:.3}{}",
                    if opts.clip_gain && !opts.metadata_only {
                        " (applied)"
                    } else {
                        " (reported, not applied)"
                    }
                ),
                None => "clip gain not read (the first JOC payload has a reserved extension)"
                    .to_string(),
            };
            writeln!(
                out,
                "program: {} bed channels, {} dynamic objects, {} JOC objects over {} downmix channels (config {}), {clip}",
                p.bed_channels().len(),
                p.dynamic_objects,
                header.num_objects,
                header.num_channels,
                header.dmx_config,
            )?;
            for line in String::from_utf8_lossy(&said_of_it).lines() {
                writeln!(remarks, "set {set_name}: {line}")?;
            }
            if tally.silenced > 0 {
                writeln!(
                    remarks,
                    "frame group {frame_index}: {}; the time of the channels is silent",
                    JocChange::Starts
                )?;
            }
            spans.push(Span {
                group: at_group,
                byte: at_byte,
                sample: origin,
                tail: 0,
                ended: None,
            });
            // the payloads are held to the programme of the output, whatever
            // another that came before the objects describes
            timeline.program = Some(p.clone());
            program = Some(p);
            if let Some(pl) = pipeline.as_mut() {
                let elements = pl.queues.len();
                let silence = vec![0; elements];
                let w = sink.as_mut().expect("created above");
                while rows_written < frame_start {
                    let count = (frame_start - rows_written).min(1536) as usize;
                    w.write_frames(std::iter::repeat_n(silence.as_slice(), count), elements);
                    w.end_unit(remarks)?;
                    rows_written += count as u64;
                }
                fade_start = (frame_start > 0).then_some(frame_start);
                if begins_alone {
                    tally.awaits = true;
                    w.add_channels(pl.channels_begin());
                    writeln!(
                        w.remarks(),
                        "frame group {frame_index}: channels alone before the first JOC objects, \
                         each at its own loudspeaker"
                    )?;
                }
            }
        }
        // what is heard of a group of other channels than the objects have
        let flat = pipeline.as_ref().is_some_and(|pl| pl.flat);
        let (made_of, whole, goes_on) = heard.take(frame, &chans, flat);
        tally.channels_of(frame, &chans, whole, goes_on);
        let others = flat && !made_of;
        if others
            && !told_of_others
            && let Some(w) = sink.as_mut()
        {
            let core = &frame.parts[0].locations;
            let names: Vec<&str> = core.iter().map(|channel| channel.name()).collect();
            writeln!(
                w.remarks(),
                "frame group {frame_index}: the channels are not those of the programme; \
                 {} of the independent substream play",
                names.join(" ")
            )?;
        }
        told_of_others = others;
        let w = sink.as_mut().expect("created above");
        // metadata: an event is `smploffst` samples past the first sample of
        // its syncframe (ETSI TS 102 366 clause H.2.2.3.2; TS 103 420 clause
        // 5.3.2 adds 1 536 per frame and has no term for the decoder). The
        // output drops the decoder delay, so sample `frame_start` of the
        // output is the first sample of this frame, on the timeline of the
        // encoder's input: no delay is taken off the event time.
        for Payload {
            oamd: o,
            offset: smploffst,
            ..
        } in &oamds
        {
            if let Some(p) = &program
                && Program::from_oamd(o) != *p
            {
                writeln!(
                    w.remarks(),
                    "warning: frame {frame_index}: the program changed; keeping the first"
                )?;
            }
            let (base, offset) = (frame_start, u64::from(*smploffst));
            if let Some(pl) = pipeline.as_mut().filter(|pl| pl.unplaced)
                && let Some(from) = first_place(base + offset, o, program.as_ref())
            {
                // nothing the objects of the part before were given holds
                timeline.current.clear();
                w.begin_anew(from);
                // but the warp mode of the output: another is counted by the
                // timeline, and none is read as warping
                if opts.warp == Some(Warp::Stream)
                    && declared_warp(o).is_none()
                    && (timeline.signalled_warp).is_some_and(|warp| warp != WarpMode::Warping)
                {
                    timeline.losses.note(LossKind::WarpModeDropped, 0, from);
                }
                pl.objects_placed(from - (rows_written - pl.taken));
            }
            let payload = TimedOamd {
                payload: o,
                sample: base + offset,
            };
            match payload.push(&mut timeline, w) {
                Ok(_) => w.note_payload(o, crate::damf::payload_start(base, offset, o)),
                Err(e) => {
                    tally.payload_errors += 1;
                    tally
                        .first_error
                        .get_or_insert_with(|| format!("frame {frame_index}: OAMD payload: {e}"));
                }
            }
        }
        core_samples += frame.samples() as u64;
        if let Some(pl) = &mut pipeline {
            pl.feed_group(frame, joc.as_ref());
            let n = pl.ready_rows();
            if n > 0 {
                let elements = pl.take_rows(n, &mut rows);
                fade_object_start(&mut rows, elements, rows_written, fade_start);
                w.write_frames(rows.chunks_exact(elements), elements);
                rows_written += n as u64;
            }
        } else {
            // as far as the audio is written once this frame is in
            let reached = (core_samples - origin).saturating_sub(DECODER_DELAY as u64);
            w.pass_frames(reached - rows_written);
            rows_written = reached;
            metadata_frames += 1;
        }
        w.end_unit(remarks)
    };

    let mut frame_bytes = 0;
    let mut filler = opts.fill_missing.then(Filler::default);
    let pass = decode_groups(
        stream,
        policy,
        &mut decoder,
        &mut frame_bytes,
        &mut |frame| {
            if let Some(begins) = asking.take(frame, source, policy, opts, sparse) {
                if let (Ok(Begins::Before(first)), true) = (&begins, channels_play) {
                    ahead.behind_channels(Some(first.found()));
                }
                *beginning.lock().unwrap_or_else(PoisonError::into_inner) = Some(begins);
            }
            // the matrices are read once, where they are used, and under
            // split nothing ends the pass
            if opts.split || ahead.goes_on(frame) {
                return None;
            }
            ahead.take(frame, &programme_payloads(frame, sparse)).2
        },
        &mut |frame| match &mut filler {
            Some(filler) => filler
                .take(frame)
                .try_for_each(|(frame, fill)| handle(&frame, Some(fill))),
            None => handle(&frame, None),
        },
    )
    .and_then(|ended| {
        if let Some((frame, fill)) = filler.as_mut().and_then(Filler::finish) {
            handle(&frame, Some(fill))?;
        }
        Ok(ended)
    });
    // `handle` borrows the pipeline, the sink and the tally; end that borrow.
    let _ = &mut handle;
    // the writes the writer still holds come before whatever the pass
    // failed on after them
    // a writer that failed took its files away (docs/output.md), and what
    // it could not remove goes with the error the run ends on
    // and under split it takes the sets before with it
    let (mut sink, mut lines) = match sink.map(|w| w.join(remarks)) {
        Some(Err(e)) => {
            sets.failed = true;
            return Err(crate::output::carrying(e, sets.discard()));
        }
        Some(Ok(Joined::Sink(sink))) => (Some(sink), Vec::new()),
        Some(Ok(Joined::Discarded(lines))) => {
            sets.failed = true;
            (None, lines)
        }
        None => (None, Vec::new()),
    };
    if pass.is_err() {
        // without its audio nothing is kept; the rest is, as partial
        if opts.metadata_only {
            lines.extend(sink.take().into_iter().flat_map(Sink::discard));
            lines.extend(sets.discard());
        } else if channels_play {
            lines.extend(sink.take().into_iter().flat_map(|mut sink| sink.given_up()));
        } else {
            lines.extend(sets.given_up(sink.take(), &mut timeline, &input));
        }
    }
    let (sync_errors, skipped, ended) =
        pass.map_err(|e| crate::output::carrying(e, lines.clone()))?;
    match ended {
        Some(Ended::Rate(stop)) => tally.rate_stop = Some(stop),
        Some(Ended::Layout(frame, stop)) => {
            tally.group_at(true, &frame);
            tally.layout_stop = Some((frame.index, stop));
        }
        None => {}
    }
    let stats = decoder.stats().clone();
    tally.decode_errors = stats.decode_errors.values().sum();
    tally.sync_errors = sync_errors;
    tally.skipped = skipped;
    let (concealed, _) = decoder.crc_concealment();
    // the count over the parts missed the checksums of the frames that are in
    // no group: those concealed, or, where none is, those not decoded
    let undelivered = concealed.saturating_sub(tally.crc_concealed);
    let undecoded = stats.undecoded_crc_failures.values().sum::<u64>();
    tally.crc_failures += undelivered.max(undecoded);
    tally.crc_concealed = concealed;
    tally.headers_lost = decoder.headers_lost();

    if sink.is_none() && sets.done.is_empty() {
        let e = match &tally.layout_stop {
            Some((group, stop @ Stop::Channels(_))) => {
                anyhow::anyhow!("frame group {group}: {stop}")
            }
            _ if begins_alone_at_all => refuse(NO_JOC.to_string()),
            _ if leading_frames > 0 || tally.crc_concealed + tally.headers_lost > 0 => {
                refuse(format!(
                    "{NO_JOC} and no usable JOC/OAMD structure followed ({} CRC failures, {} syncframes concealed)",
                    tally.crc_failures,
                    tally.crc_concealed + tally.headers_lost
                ))
            }
            _ => anyhow::anyhow!("no decodable frames"),
        };
        return Err(crate::output::carrying(e, lines));
    }
    let cut = (tally.rate_stop.is_some() || tally.layout_stop.is_some())
        .then_some(crate::output::Cut::Layout);
    // before the files take their names: an output that cannot have its name
    // has the samples too
    let record_tail = |spans: &[Span]| {
        let tail = spans.last().map_or(0, |span| span.tail);
        if tail > 0 && opts.joc.low_fir.is_none() {
            source.record().flushed_tail(tail);
        }
    };
    // the last set: the one still open, or, where only channels came after it,
    // the last one closed
    let mut last = if let Some(mut sink) = sink {
        if let Some(cut) = cut {
            sink.ends_early(cut);
        }
        // the output is as long as the core minus the decoder delay
        let mut last = LastRows {
            samples: core_samples - origin,
            written: &mut rows_written,
            fade_start,
            closed: &mut closed,
            span: spans.last_mut(),
        };
        if let Some(pl) = &mut pipeline {
            let elements = last.of(pl, &mut rows);
            if let Err(e) = sink.write_frames(rows.chunks_exact(elements), elements) {
                // a write that fails takes the files away (docs/output.md)
                let mut lines = sink.discard();
                lines.extend(sets.discard());
                return Err(crate::output::carrying(e.into(), lines));
            }
        } else {
            sets.metadata_frames = Some(last.without_audio());
        }
        closed.rows += rows_written;
        record_tail(&spans);
        match sets.finish(sink, &mut timeline) {
            Ok(last) => last,
            Err(e) => return Err(crate::output::carrying(e, sets.discard())),
        }
    } else {
        record_tail(&spans);
        sets.done.pop().expect("a set was closed")
    };
    // the sets take their names together, or none of them does
    let mut delivered: Vec<_> = sets.done.iter_mut().map(|set| &mut set.summary).collect();
    delivered.push(&mut last.summary);
    crate::damf::deliver(&mut delivered, cut, &input)?;
    let earlier = std::mem::take(&mut sets.done);
    let total = |of: fn(&SetDone) -> u64| earlier.iter().map(of).sum::<u64>() + of(&last);
    let (payloads, restatements, out_of_order) = (
        total(|set| set.payloads),
        total(|set| set.restatements),
        total(|set| set.out_of_order),
    );
    let mut losses = last.losses;
    if let Some(to) = &opts.render {
        crate::render::forget_unused(to, &mut losses);
    }
    Ok(Written {
        opts: opts.clone(),
        track: source.track().cloned(),
        rate,
        sink: last.summary,
        elapsed: started.elapsed().as_secs_f64(),
        payloads,
        restatements,
        out_of_order,
        tally,
        frames_without_joc,
        frames_without_oamd,
        splices: closed.splices,
        seq_gaps: closed.seq_gaps,
        frames: closed.frames + metadata_frames + leading_frames,
        rows_written: closed.rows,
        bytes: frame_bytes + skipped,
        losses,
        stats,
        compat,
        earlier,
        spans,
        outside,
        input: if opts.loss_report.is_some() {
            input
        } else {
            crate::output::OutputGuard::default()
        },
    })
}

/// Frame groups the core decode hands over at a time, the bytes past which
/// it hands over fewer, and the steps, for a stretch that makes no group.
const GROUPS_AHEAD: usize = 8;
const BYTES_AHEAD: usize = 2 << 20;
const STEPS_AHEAD: usize = 1024;

/// What a decoded group is charged for: its samples, once as coded and once
/// as the programme's, and its skip fields.
fn held_by(frame: &ProgramFrame) -> usize {
    let coded: usize = frame
        .parts
        .iter()
        .map(|p| {
            p.decoded.pcm.iter().map(Vec::len).sum::<usize>() * size_of::<f32>()
                + p.decoded.skip_fields.iter().map(Vec::len).sum::<usize>()
        })
        .sum();
    coded + frame.channels() * frame.samples() * size_of::<f32>()
}

/// A step of the core decode: a frame group, something the watcher of the
/// source is told, or the wish to read on.
#[derive(Debug)]
enum Step {
    Begin(&'static str, u64),
    At(u64),
    Finish(u64),
    End,
    Group(Box<ProgramFrame>),
    Read,
}

/// The steps the core decode has taken ahead and not handed over yet.
#[derive(Debug)]
struct Ahead {
    batch: Vec<Step>,
    groups: usize,
    held: usize,
    to: SyncSender<Vec<Step>>,
    /// Told when a [`Step::Read`] is come to.
    read_on: Receiver<()>,
}

impl Ahead {
    fn new(to: SyncSender<Vec<Step>>, read_on: Receiver<()>) -> Self {
        Self {
            batch: Vec::new(),
            groups: 0,
            held: 0,
            to,
            read_on,
        }
    }

    /// Takes a step; an error where nobody wants the steps any more.
    fn step(&mut self, step: Step) -> Result<()> {
        if let Step::Group(frame) = &step {
            self.groups += 1;
            self.held += held_by(frame);
        }
        self.batch.push(step);
        if self.groups >= GROUPS_AHEAD
            || self.held >= BYTES_AHEAD
            || self.batch.len() >= STEPS_AHEAD
        {
            self.hand_over()?;
        }
        Ok(())
    }

    fn hand_over(&mut self) -> Result<()> {
        (self.groups, self.held) = (0, 0);
        self.to
            .send(std::mem::take(&mut self.batch))
            .context(GIVEN_UP)
    }

    /// Waits until every step taken has been done, which is when one thread
    /// would read on.
    fn before_read(&mut self) -> Result<()> {
        self.step(Step::Read)?;
        self.hand_over()?;
        self.read_on.recv().context(GIVEN_UP)
    }
}

/// What ends a core decode whose steps nobody takes; nobody is told it.
const GIVEN_UP: &str = "the pass was given up";

/// The watcher of the source as the core decode reads it: what it is told
/// is told again, in its place among the groups, by the thread that takes
/// the steps. The command line draws and logs on its main thread alone.
#[derive(Debug)]
struct Recorder(Arc<Mutex<Ahead>>);
struct RecordedWalk(Arc<Mutex<Ahead>>);

fn steps_of(ahead: &Mutex<Ahead>) -> MutexGuard<'_, Ahead> {
    ahead.lock().expect("a step does not panic")
}

impl Watcher for Recorder {
    fn begin(&self, what: &'static str, total: u64) -> Box<dyn Walk> {
        let _ = steps_of(&self.0).step(Step::Begin(what, total));
        Box::new(RecordedWalk(Arc::clone(&self.0)))
    }
}

// a pass given up is told so by its next group or read
impl Walk for RecordedWalk {
    fn at(&mut self, done: u64) {
        let _ = steps_of(&self.0).step(Step::At(done));
    }

    fn finish(&mut self, done: u64) {
        let _ = steps_of(&self.0).step(Step::Finish(done));
    }
}

impl Drop for RecordedWalk {
    fn drop(&mut self) {
        let _ = steps_of(&self.0).step(Step::End);
    }
}

/// What a core decode calls before every read of its source, and with every
/// frame group. An error of either ends it.
type BeforeRead<'a> = dyn FnMut() -> Result<()> + 'a;
type ToGroup<'a> = dyn FnMut(ProgramFrame) -> Result<()> + 'a;

/// What tells of a frame group why the output ends before it, if it does. It
/// is asked on the thread that decodes, so that no group after it is counted.
type StopAt<'a> = dyn FnMut(&ProgramFrame) -> Option<Stop> + Send + 'a;

/// Where an output of one layout ends before its stream does.
#[derive(Debug)]
enum Ended {
    Rate(RateStop),
    /// Before this group.
    Layout(Box<ProgramFrame>, Stop),
}

/// Decodes the core of `source`, cut under `policy` ([`for_each_cut`]), and
/// gives every frame group to `handle`, in order: the sync errors, the bytes
/// skipped, and where the output ends before the stream does, if it does:
/// where the sampling frequency changes, or `stop` says so of a group. Nothing
/// is decoded or counted from there on.
///
/// The core of a file or of bytes in memory is decoded ahead of `handle`. A
/// stream read as it arrives is read no further than what is made of it, so
/// that nothing waits for bytes that are not there yet.
fn decode_groups(
    source: &crate::source::Source,
    policy: OnCrcError,
    decoder: &mut ProgramDecoder,
    frame_bytes: &mut u64,
    stop: &mut StopAt<'_>,
    handle: &mut ToGroup<'_>,
) -> Result<(u64, u64, Option<Ended>)> {
    let mut core = |source: &crate::source::Source,
                    before_read: &mut BeforeRead<'_>,
                    group: &mut ToGroup<'_>| {
        decode_core(
            source,
            policy,
            decoder,
            frame_bytes,
            stop,
            before_read,
            group,
        )
    };
    if source.is_at_hand() {
        decode_ahead(Builder::new(), source, &mut core, handle)
    } else {
        core(source, &mut || Ok(()), handle)
    }
}

/// The pass of [`decode_groups`] over the frames.
fn decode_core(
    source: &crate::source::Source,
    policy: OnCrcError,
    decoder: &mut ProgramDecoder,
    frame_bytes: &mut u64,
    stop: &mut StopAt<'_>,
    before_read: &mut BeforeRead<'_>,
    group: &mut ToGroup<'_>,
) -> Result<(u64, u64, Option<Ended>)> {
    let mut rate = Rate::default();
    let mut stopped = None;
    let mut groups = 0;
    let (mut sync_errors, mut skipped) = (0, 0);
    for_each_cut_read(source, policy, before_read, |cut| {
        if stopped.is_some() {
            return Ok(());
        }
        let input = match cut {
            Cut::Frame(input) => input,
            Cut::Gap {
                sync_error, bytes, ..
            } => {
                sync_errors += u64::from(sync_error);
                skipped += bytes;
                return Ok(());
            }
        };
        let bytes = input.bytes().len() as u64;
        let left = rate.left_at(decoder, &input);
        if left.is_some() {
            decoder.finish()?;
        } else {
            // the bytes of a frame whose header does not read are skipped
            if input.is_lost() {
                sync_errors += 1;
                skipped += bytes;
            } else {
                *frame_bytes += bytes;
            }
            decoder.push_input(&input)?;
        }
        while let Some(frame) = decoder.pop() {
            groups = frame.index + 1;
            if let Some(why) = stop(&frame) {
                stopped = Some(Ended::Layout(Box::new(frame), why));
                return Ok(());
            }
            group(frame)?;
        }
        stopped = left.map(|from| {
            Ended::Rate(RateStop {
                group: groups,
                offset: input.offset(),
                from,
                to: input.header().sample_rate,
            })
        });
        Ok(())
    })?;
    if stopped.is_none() {
        decoder.finish()?;
        while let Some(frame) = decoder.pop() {
            if let Some(why) = stop(&frame) {
                stopped = Some(Ended::Layout(Box::new(frame), why));
                break;
            }
            group(frame)?;
        }
    }
    Ok((sync_errors, skipped, stopped))
}

/// Runs `core` on a thread of its own, one `builder` makes, ahead of `handle`
/// on this one. `core` is given the source, what to call before every read
/// of it and what to give every group to. Where the system gives no thread,
/// both run on this one.
///
/// At most four batches are held: one being filled, two that wait and one
/// being handled, each of [`GROUPS_AHEAD`] groups, or [`BYTES_AHEAD`] bytes
/// and one group. The source is read on only once every group before has
/// been handled, so no more of it is read than on one thread, whatever
/// follows a group that fails. What stops the core decode, an error or a
/// panic, is met after every group decoded before it has been handled, and
/// not at all where `handle` failed on one of them: the order it has on one
/// thread. The panic hook alone tells a panic where the core decode meets it.
fn decode_ahead<T: Send>(
    builder: Builder,
    source: &crate::source::Source,
    core: &mut (
             impl FnMut(&crate::source::Source, &mut BeforeRead<'_>, &mut ToGroup<'_>) -> Result<T>
             + Send
         ),
    handle: &mut ToGroup<'_>,
) -> Result<T> {
    let ahead_core = &mut *core;
    let ahead = std::thread::scope(|scope| {
        // both let go of however this ends, which ends the core decode
        let (may_read, read_on) = channel();
        let (to, steps) = sync_channel(2);
        let ahead = Arc::new(Mutex::new(Ahead::new(to, read_on)));
        let recorded = source
            .clone()
            .watched(Arc::new(Recorder(Arc::clone(&ahead))));
        let begun = builder.spawn_scoped(scope, move || {
            let ended = catch_unwind(AssertUnwindSafe(|| {
                ahead_core(
                    &recorded,
                    &mut || steps_of(&ahead).before_read(),
                    &mut |frame| steps_of(&ahead).step(Step::Group(Box::new(frame))),
                )
            }));
            let _ = steps_of(&ahead).hand_over();
            ended
        });
        let Ok(thread) = begun else {
            return Ok(None);
        };
        let mut walk = None;
        for step in steps.iter().flatten() {
            match (step, &mut walk) {
                (Step::Begin(what, total), _) => walk = Some(source.walk(what, total)),
                (Step::At(done), Some(walk)) => walk.at(done),
                (Step::Finish(done), Some(walk)) => walk.finish(done),
                (Step::At(_) | Step::Finish(_) | Step::End, _) => walk = None,
                (Step::Group(frame), _) => handle(*frame)?,
                (Step::Read, _) => {
                    let _ = may_read.send(());
                }
            }
        }
        match thread.join() {
            Ok(Ok(ended)) => ended.map(Some),
            Ok(Err(panic)) | Err(panic) => resume_unwind(panic),
        }
    })?;
    match ahead {
        Some(ended) => Ok(ended),
        None => core(source, &mut || Ok(()), handle),
    }
}

/// The loss report's `policy` under `--joc-compat dolby` or `dolby-unmuted`:
/// the mode and the three rules it ran, by the names the tap gives them
/// (decision D20 of round 8). `None` under `standard`, whose report is the
/// one it always was.
fn compat_policy(compat: JocCompat) -> Option<Value> {
    (compat != JocCompat::Standard).then(|| {
        json!({
            "joc_compat": compat.name(),
            "first_frame": tap::first_frame_name(compat.first_frame()),
            "splice": tap::splice_name(compat.splice()),
            "gap": tap::gap_name(compat.gap()),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eac3::for_each_frame;

    use oadec_bits::BitWriter;

    /// The files of an E-AC-3 object output that broke off and could not be
    /// removed go with the error the run ends on.
    #[cfg(windows)]
    #[test]
    fn r19_p14_what_a_broken_run_could_not_remove_goes_with_its_error() {
        use std::os::windows::fs::OpenOptionsExt as _;
        type Held = std::sync::Arc<std::sync::Mutex<Vec<(std::path::PathBuf, std::fs::File)>>>;
        /// Ends in an error, holding what the run has made by then.
        struct Breaks {
            from: std::io::Cursor<Vec<u8>>,
            dir: std::path::PathBuf,
            held: Held,
        }
        impl std::io::Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.from.read(buf)?;
                let mut held = self.held.lock().unwrap();
                if n == 0 && held.is_empty() {
                    for made in std::fs::read_dir(&self.dir)? {
                        let path = made?.path();
                        // read and written by others, and not removed
                        let hold = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0x1 | 0x2)
                            .open(&path)?;
                        held.push((path, hold));
                    }
                }
                match n {
                    0 => Err(io::Error::other("the line is gone")),
                    n => Ok(n),
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("oadec-joc-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let held = Held::default();
        let input = Breaks {
            from: std::io::Cursor::new(
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../oadec-cli/tests/fixtures/authored-scene.ec3"
                ))
                .to_vec(),
            ),
            dir: dir.clone(),
            held: held.clone(),
        };
        let source = crate::source::Source::once("a pipe", input).unwrap();
        // without its audio, a set that broke off is taken away
        let opts = Options {
            metadata_only: true,
            ..Options::default()
        };
        let e = write(&source, &dir.join("o"), &opts, &mut io::sink())
            .err()
            .unwrap_or_else(|| panic!("the input broke off"));
        assert!(format!("{e:#}").contains("the line is gone"), "{e:#}");
        let lines = crate::output::not_taken_back(&e);
        let held = std::mem::take(&mut *held.lock().unwrap());
        assert!(!held.is_empty());
        assert_eq!(lines.len(), held.len(), "{lines:?}");
        for (path, _) in &held {
            let begins = crate::output::not_taken_back_line(path);
            assert_eq!(
                lines.iter().filter(|l| l.starts_with(&begins)).count(),
                1,
                "{begins}: {lines:?}"
            );
        }
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A source that has gone by the time the output is made is named in the
    /// error, and leaves no output.
    #[test]
    fn r21_p8b_a_source_that_is_gone_is_named() {
        let dir = std::env::temp_dir().join(format!("oadec-joc-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("gone.ec3");
        let source = crate::source::Source::file(&path);
        let opts = Options::default();
        let e = write(&source, &dir.join("out"), &opts, &mut io::sink()).unwrap_err();
        assert_eq!(e.to_string(), format!("opening {}", path.display()));
        let cause = e.downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::NotFound);
        assert!(!dir.exists());
    }

    /// The samples the counter gives go to the bytes skipped before the
    /// group. A syncframe of the group itself whose header does not read has
    /// its place, so its bytes took none of them, and they are told apart.
    #[test]
    fn missing_samples_are_not_those_of_a_syncframe_that_has_its_place() {
        #[derive(Default)]
        struct Gaps(Vec<(u64, u64, Option<u32>)>);
        impl crate::object_stream::ObjectSink for Gaps {
            fn on_event(
                &mut self,
                event: crate::object_stream::ObjectEvent<'_>,
            ) -> crate::object_stream::SinkResult {
                if let crate::object_stream::ObjectEvent::Finding(ObjectFinding::Gap {
                    offset,
                    bytes,
                    samples,
                    ..
                }) = event
                {
                    self.0.push((offset, bytes, samples));
                }
                Ok(())
            }
        }
        let skipped = |offset, group| Skipped {
            gap: Ac3Gap {
                offset,
                sync_error: true,
                bytes: 70,
            },
            group,
        };
        for (group, told) in [
            (None, vec![(400, 70, Some(1536))]),
            (Some(500), vec![(400, 70, None), (500, 0, Some(1536))]),
        ] {
            let mut stream = JocStream::new(&ObjectStreamOptions::default());
            stream.gaps.push_back(skipped(400, group));
            let mut gaps = Gaps::default();
            stream
                .tell_gaps(3, 0, 500, Some(Some(1536)), &mut Delivery::new(&mut gaps))
                .unwrap();
            assert_eq!(gaps.0, told);
        }
    }

    /// The rounding without the C runtime gives what `round` and `clamp`
    /// gave: at the ends of the range and past them, at infinity and NaN,
    /// at every half step and the doubles either side of it, and at random
    /// values of every size.
    #[test]
    fn samples_round_to_24_bits_as_round_rounded_them() {
        let old = |v: f64| (v * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
        let mut values = vec![
            0.0,
            -0.0,
            f64::NAN,
            -f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            -f64::MIN_POSITIVE,
            1e300,
            -1e300,
            9.3e18,
            -9.3e18,
        ];
        // every half step from below the range to above it, by samples
        for k in [
            -8_388_610i64,
            -8_388_609,
            -8_388_608,
            -8_388_607,
            -2,
            -1,
            0,
            1,
            2,
        ]
        .into_iter()
        .chain([8_388_605, 8_388_606, 8_388_607, 8_388_608, 8_388_609])
        .chain((-2000..2000).map(|k| k * 4177))
        {
            for half in [0.0, 0.5] {
                let at = (k as f64 + half) / 8_388_608.0;
                values.extend([at, f64::from_bits(at.to_bits() + 1)]);
                if at != 0.0 {
                    values.push(f64::from_bits(at.to_bits() - 1));
                }
            }
        }
        let mut seed = 0x853C_49E6_748F_EA9Bu64;
        for _ in 0..200_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            values.push(match seed % 3 {
                0 => f64::from_bits(seed),
                1 => (seed >> 11) as f64 / (1u64 << 53) as f64 * 2.5 - 1.25,
                _ => ((seed >> 40) as f64 - 8_388_608.0) / 8_388_608.0,
            });
        }
        for v in values {
            assert_eq!(to_i24(v), old(v), "{v:e} ({:#x})", v.to_bits());
        }
    }

    /// Finding F3 of the round 8 review: what `--joc-compat dolby` says
    /// where it has nothing to act on comes ahead of the first thing the
    /// decode says, once, or at the end of a decode that says nothing; a
    /// decode refused before it says anything never says it; and under
    /// `Standard` the remarks are the decode's alone.
    #[test]
    fn nothing_to_do_is_said_ahead_of_the_decodes_first_word() {
        let line = format!("{JOC_COMPAT_NOTHING_TO_DO}\n");
        let said = |compat: JocCompat, words: &[&str], ends: bool| {
            let mut out = Vec::new();
            let mut remarks = JocCompatRemarks::new(compat, &mut out);
            for w in words {
                writeln!(remarks, "{w}").unwrap();
            }
            remarks.flush().unwrap();
            if ends {
                remarks.finish().unwrap();
            }
            String::from_utf8(out).unwrap()
        };
        let words = ["program: one", "summary: two"];
        assert_eq!(
            said(JocCompat::Dolby, &words, true),
            format!("{line}program: one\nsummary: two\n")
        );
        assert_eq!(said(JocCompat::Dolby, &[], true), line);
        assert_eq!(
            said(JocCompat::Dolby, &[], false),
            "",
            "refused before a word"
        );
        for ends in [false, true] {
            assert_eq!(
                said(JocCompat::Standard, &words, ends),
                "program: one\nsummary: two\n"
            );
        }
        let unmuted = format!("{JOC_COMPAT_UNMUTED_NOTHING_TO_DO}\n");
        assert_eq!(
            said(JocCompat::DolbyUnmuted, &words, true),
            format!("{unmuted}program: one\nsummary: two\n")
        );
        assert_eq!(said(JocCompat::DolbyUnmuted, &[], true), unmuted);
    }

    /// Round 10: each mode says its own line, `standard` none; and the loss
    /// report's `policy` names the mode and its three rules, `standard` none.
    #[test]
    fn each_mode_says_its_own_line_and_policy() {
        assert_eq!(compat_line(JocCompat::Standard), None);
        assert_eq!(compat_line(JocCompat::Dolby), Some(JOC_COMPAT_DOLBY));
        assert_eq!(
            compat_line(JocCompat::DolbyUnmuted),
            Some(JOC_COMPAT_DOLBY_UNMUTED)
        );
        assert_eq!(nothing_to_do_line(JocCompat::Standard), None);
        assert_eq!(
            nothing_to_do_line(JocCompat::Dolby),
            Some(JOC_COMPAT_NOTHING_TO_DO)
        );
        assert_eq!(
            nothing_to_do_line(JocCompat::DolbyUnmuted),
            Some(JOC_COMPAT_UNMUTED_NOTHING_TO_DO)
        );
        assert_eq!(compat_policy(JocCompat::Standard), None);
        assert_eq!(
            compat_policy(JocCompat::DolbyUnmuted),
            Some(json!({
                "joc_compat": "dolby-unmuted",
                "first_frame": "own-matrix",
                "splice": "reset-ramp",
                "gap": "reset-ramp",
            }))
        );
        assert_eq!(
            compat_policy(JocCompat::Dolby).map(|p| p["joc_compat"].clone()),
            Some(json!("dolby"))
        );
    }

    /// The smallest JOC payload there is: a 5.X downmix and one object, absent.
    fn joc_payload(ext_config: u32) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.write(0, 3); // joc_dmx_config_idx
        w.write(0, 6); // joc_num_objects_bits: one object
        w.write(ext_config, 3); // joc_ext_config_idx
        w.write(4, 3); // joc_clipgain_x_bits: 2^0
        w.write(0, 5); // joc_clipgain_y_bits
        w.write(7, 10); // joc_seq_count_bits
        w.write(0, 1); // b_joc_obj_present
        w.finish()
    }

    /// An EMDF container as a skip field carries it, sync word and length
    /// included, holding one JOC payload of `data` configured as DEE writes it.
    fn emdf_with_joc(data: &[u8]) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.write(0, 2); // emdf_version
        w.write(0, 3); // key_id
        w.write(PAYLOAD_ID_JOC, 5);
        w.write(0, 1); // smploffste
        w.write(0, 1); // duratione
        w.write(1, 1); // groupide
        w.write(0, 3); // groupid 0, no further group
        w.write(0, 1); // codecdatae
        w.write(0, 1); // discard_unknown_payload
        w.write(1, 1); // payload_frame_aligned
        w.write(0, 2); // create_duplicate, remove_duplicate
        w.write(0, 7); // priority, proc_allowed
        w.write(data.len() as u32, 8); // emdf_payload_size
        w.write(0, 1); // no further group
        for &b in data {
            w.write(u32::from(b), 8);
        }
        w.write(0, 5); // the payload list ends
        w.write(0, 4); // no protection words
        let body = w.finish();
        let mut out = vec![0x58, 0x38];
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend(body);
        out
    }

    /// The first samples of an element are the delay of the decoder and are
    /// dropped, however many calls they come in; what follows is queued in
    /// the order it came.
    #[test]
    fn the_samples_of_an_element_are_queued_after_the_delay_is_dropped() {
        let mut queue = VecDeque::new();
        let mut to_drop = 5;
        // fewer than the delay: all dropped, and the delay is that much less
        queue_up(&mut queue, &mut to_drop, [1.0, 2.0, 3.0].into_iter());
        assert_eq!((queue.len(), to_drop), (0, 2));
        // the rest of the delay, and the first samples that are kept
        queue_up(&mut queue, &mut to_drop, [4.0, 5.0, 6.0, 7.0].into_iter());
        assert_eq!((Vec::from(queue.clone()), to_drop), (vec![6.0, 7.0], 0));
        // nothing is dropped after that
        queue_up(&mut queue, &mut to_drop, [8.0].into_iter());
        assert_eq!(
            (Vec::from(queue.clone()), to_drop),
            (vec![6.0, 7.0, 8.0], 0)
        );
        // and nothing queued is nothing changed
        queue_up(&mut queue, &mut to_drop, std::iter::empty());
        assert_eq!(queue.len(), 3);
    }

    /// Rows come off the queues a sample of every element in turn, as 24-bit
    /// values, rounded and clipped. A queue that has run short gives silence,
    /// and what was not taken stays for the next call. The buffer is the rows
    /// it was last asked for, whatever it held.
    #[test]
    fn rows_come_off_the_queues_a_sample_of_every_element_in_turn() {
        let mut queues = vec![
            VecDeque::from(vec![0.25, 0.5, -1.0, 2.0]),
            VecDeque::from(vec![-0.25, 1.0 / 16_777_216.0]),
            VecDeque::from(vec![0.0, 0.0, 0.0, 0.75, 0.125]),
        ];
        let mut rows = vec![7; 40];
        rows_off(&mut queues, 3, &mut rows);
        assert_eq!(
            rows,
            [
                2_097_152, -2_097_152, 0, // the first sample of each
                4_194_304, 1, 0, // half a step rounds away from zero
                -8_388_608, 0, 0, // the second queue has run short
            ]
        );
        assert_eq!(Vec::from(queues[0].clone()), [2.0]);
        assert!(queues[1].is_empty());
        assert_eq!(Vec::from(queues[2].clone()), [0.75, 0.125]);
        // a value beyond full scale is clipped, and fewer rows are fewer values
        rows_off(&mut queues, 1, &mut rows);
        assert_eq!(rows, [8_388_607, 0, 6_291_456]);
        // no rows are no values
        rows_off(&mut queues, 0, &mut rows);
        assert!(rows.is_empty());
        assert_eq!(Vec::from(queues[2].clone()), [0.125]);
    }

    /// An object is written as the element the program gives it: the beds
    /// that are not an LFE first, then the objects, in their order, with an
    /// LFE taken from the core in between. An object the program does not
    /// use is written nowhere.
    #[test]
    fn an_object_is_written_as_the_element_the_program_gives_it() {
        let sources = [
            Source::Object(0),
            Source::Object(1),
            Source::Core(5),
            Source::Object(2),
            Source::Object(3),
        ];
        assert_eq!(
            object_elements(&sources, 6),
            [Some(0), Some(1), Some(3), Some(4), None, None]
        );
        assert_eq!(object_elements(&sources[..0], 2), [None, None]);
        assert!(object_elements(&sources, 0).is_empty());
    }

    /// The first `n` frame groups of the committed E-AC-3 fixture, decoded.
    fn fixture_groups(n: usize) -> Vec<ProgramFrame> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let source = crate::source::Source::file(Path::new(path));
        let mut decoder = ProgramDecoder::new(oadec_eac3::Options::default());
        let mut groups = Vec::new();
        for_each_frame(&source, |_, bytes, header| {
            decoder.push(bytes, header)?;
            while let Some(group) = decoder.pop() {
                if groups.len() < n {
                    groups.push(group);
                }
            }
            Ok(())
        })
        .expect("the fixture");
        groups
    }

    /// A frame that is damaged states nothing and declares nothing; whether
    /// the group is sound is asked of the substream of the metadata alone.
    #[test]
    fn a_damaged_frame_beside_the_metadata_says_nothing() {
        let mut groups = fixture_groups(2);
        let mut beside = groups[1].parts.remove(0);
        let mut group = groups.remove(0);
        beside.key.0 = oadec_eac3::StreamType::Dependent as u8;
        beside.decoded.bsi.addbsi.clear();
        group.parts.push(beside);
        let seen = crate::joc_part::JocSeen::of(&group);
        assert!(seen.declares && seen.independent.is_some() && seen.sound);
        for (crc_ok, concealed) in [(false, false), (true, true)] {
            let independent = &mut group.parts[0].decoded;
            (independent.crc_ok, independent.concealed) = (crc_ok, concealed);
            let seen = crate::joc_part::JocSeen::of(&group);
            assert!(!seen.declares && seen.independent.is_none() && seen.sound);
        }
    }

    /// A part without objects adds its channels to the rows once.
    #[test]
    fn the_channels_of_a_part_without_objects_are_added_once() {
        let groups = fixture_groups(2);
        let fields = &groups[0].metadata_part().decoded.skip_fields;
        let first = frame_payloads(fields, SparseReading::Measured, true);
        let channels = &groups[0].layout.channels;
        let mut pipeline = Pipeline::new(
            &first.joc.as_ref().expect("a JOC payload").header(),
            &Program::from_oamd(&first.oamd[0].oamd),
            channels,
            true,
            false,
            SteepReading::Measured,
            &JocOverrides::default(),
            &mut std::io::sink(),
        )
        .expect("a pipeline");
        let elements = pipeline.sources.len();
        let expected = bed_channels(channels).expect("a place for each");
        assert_eq!(expected.len(), 6);
        assert_eq!(pipeline.objects_end(channels), expected);
        pipeline.objects_begin();
        assert!(pipeline.unplaced);
        // what ends before it had a place waits for none in the channels
        assert_eq!(pipeline.objects_end(channels), []);
        assert!(!pipeline.unplaced);
        assert_eq!(pipeline.sources.len(), elements + 6);

        // the part the channels have goes on from where it is, whatever is
        // to come in there
        let mut parts = |fed: u64, placed: Option<u64>, rows: &[u64]| -> Vec<f64> {
            pipeline.fed = fed;
            match placed {
                Some(at) => pipeline.objects_placed(at),
                None => assert_eq!(pipeline.objects_end(channels), []),
            }
            rows.iter().map(|&row| pipeline.channels_at(row)).collect()
        };
        let half = 0.5 / 256.0;
        assert_eq!(parts(5120, None, &[4000, 4864, 6000]), [1.0; 3]);
        let rows = [6143, 6144, 6272, 6399, 6400];
        let expected = [1.0, 1.0 - half, 0.5 - half, half, 0.0];
        assert_eq!(parts(0, Some(6144), &rows), expected);
        // half way to the objects, and back
        let rows = [6271, 6272, 6272 + 255, 6272 + 256];
        let turned = 0.5 - half;
        let step = (1.0 - turned) * half;
        assert_eq!(
            parts(6272 + 256, None, &rows),
            [0.5 + half, turned + step, 1.0 - step, 1.0]
        );
        // the objects end before they came in
        assert_eq!(parts(0, Some(9000), &[8999, 9256]), [1.0, 0.0]);
        assert_eq!(parts(8800 + 256, None, &[8799, 8800, 9256]), [1.0; 3]);
    }

    /// The pipeline the first group of the fixture opens.
    fn fixture_pipeline() -> Pipeline {
        let groups = fixture_groups(1);
        let fields = &groups[0].metadata_part().decoded.skip_fields;
        let first = frame_payloads(fields, SparseReading::Measured, true);
        Pipeline::new(
            &first.joc.as_ref().expect("a JOC payload").header(),
            &Program::from_oamd(&first.oamd[0].oamd),
            &groups[0].layout.channels,
            true,
            false,
            SteepReading::Measured,
            &JocOverrides::default(),
            &mut std::io::sink(),
        )
        .expect("a pipeline")
    }

    /// An output shorter than what the filter banks hold back has no more of
    /// it than its length.
    #[test]
    fn r20_p7_the_flushed_tail_is_no_longer_than_the_output() {
        let mut pipeline = fixture_pipeline();
        for (taken, tail) in [
            (0, 0),
            (1, 1),
            (JOC_TAIL - 1, JOC_TAIL - 1),
            (5000, JOC_TAIL),
        ] {
            pipeline.taken = taken;
            assert_eq!(pipeline.flushed_tail(), tail);
        }
    }

    /// Each group left out had its number of the 1023, whose turn a long
    /// silence goes round many times.
    #[test]
    fn r21_p1_groups_left_out_are_counted_round() {
        let mut pipeline = fixture_pipeline();
        for (before, groups, next) in [
            (1, 0, 1),
            (1000, 22, 1022),
            (1000, 1023, 1000),
            (3, 4097, 8),
        ] {
            pipeline.next_seq = Some(before);
            pipeline.left_out(groups);
            assert_eq!(pipeline.next_seq, Some(next), "{before} and {groups}");
        }
    }

    /// Of the substreams that stalled, those that left where a part ends are no
    /// fault of an output of objects, and those lost between two groups of one
    /// part are, whatever other parts there are.
    #[test]
    fn r20_p7_a_substream_that_leaves_inside_a_part_is_a_fault() {
        // whether a part ends before each group, and the last frames in it
        type Groups = [(bool, u32)];
        let cases: [(&Groups, u64); 6] = [
            (&[(false, 1), (true, 0)], 2),
            (&[(false, 2), (true, 1), (true, 0)], 0),
            (&[(false, 1), (false, 0)], 3),
            (&[(false, 1), (false, 0), (true, 0)], 3),
            (&[(true, 1), (false, 0), (false, 1), (true, 0)], 2),
            (&[(false, 0), (true, 1)], 3),
        ];
        for (groups, told) in cases {
            let mut tally = Tally::default();
            for &(ends, leaving) in groups {
                tally.parts_at(ends, leaving);
            }
            let stats = oadec_eac3::ProgramStats {
                stalled_substreams: 3,
                ..oadec_eac3::ProgramStats::default()
            };
            let found = tally.findings(&stats, &LossLedger::default());
            let want = format!("{told} substreams flushed after they stopped supplying frames");
            let want: Vec<String> = (told > 0).then_some(want).into_iter().collect();
            assert_eq!(found.entries(), want, "{groups:?}");
        }
    }

    /// The groups left out before a group are of the part before it: a
    /// substream lost right before them is lost inside the part, and one that
    /// left with the last of them left with it.
    #[test]
    fn r21_p1_a_substream_lost_before_silence_left_out_is_a_fault() {
        // the last frames of the group before, and of the last one left out
        for (before, left_out, ends, told, first) in [
            (1, 0, true, 3, Some("before")),
            (0, 1, true, 2, None),
            (1, 1, true, 2, Some("before")),
            (0, 1, false, 3, Some("left out")),
        ] {
            let mut frame = fixture_groups(1).remove(0);
            let mut tally = Tally::default();
            let said = |n: u32, what: &str| (n > 0).then(|| what.to_string());
            frame.departed_substreams = before;
            frame.departure = said(before, "before");
            tally.group_at(false, &frame);
            frame.departed_substreams = 0;
            frame.departure = None;
            frame.groups_left_out = 2;
            frame.departed_left_out = left_out;
            frame.departure_left_out = said(left_out, "left out");
            tally.group_at(ends, &frame);
            let stats = oadec_eac3::ProgramStats {
                stalled_substreams: 3,
                ..oadec_eac3::ProgramStats::default()
            };
            let found = tally.findings(&stats, &LossLedger::default());
            let want = format!("{told} substreams flushed after they stopped supplying frames");
            assert_eq!(found.entries(), [want], "{before}, {left_out}, {ends}");
            assert_eq!(found.first(), first, "{before}, {left_out}, {ends}");
        }
    }

    /// A change the output did not come to is named as the decoder says it, and
    /// only where one is told.
    #[test]
    fn r21_p10_a_change_behind_the_output_has_a_name() {
        let tally = Tally {
            followed: 1,
            ..Tally::default()
        };
        for (layout_changes, first) in [(1, None), (2, Some("a change"))] {
            let stats = oadec_eac3::ProgramStats {
                layout_changes,
                first_error: Some("a change".to_string()),
                ..oadec_eac3::ProgramStats::default()
            };
            let found = tally.findings(&stats, &LossLedger::default());
            assert_eq!(found.first(), first);
            assert_eq!(found.is_clean(), first.is_none());
        }
        // a substream that left with its part, where no channel changed
        let tally = Tally {
            departed: 1,
            ..Tally::default()
        };
        for (stalled_substreams, first) in [(1, None), (2, Some("a substream"))] {
            let stats = oadec_eac3::ProgramStats {
                stalled_substreams,
                first_error: Some("a substream".to_string()),
                ..oadec_eac3::ProgramStats::default()
            };
            let found = tally.findings(&stats, &LossLedger::default());
            assert_eq!(found.first(), first);
        }
    }

    /// A render goes on over channels that have a place among its beds, and
    /// ends at others as an object output does at any.
    #[test]
    fn a_part_without_objects_is_played_only_where_its_channels_have_a_place() {
        let objects = fixture_groups(1).remove(0);
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-20-48000.ec3"
        );
        let mut decoder = ProgramDecoder::new(oadec_eac3::Options::default());
        let source = crate::source::Source::file(Path::new(path));
        for_each_frame(&source, |_, bytes, header| {
            Ok(decoder.push(bytes, header).map(drop)?)
        })
        .expect("the fixture");
        let mut flat = decoder.pop().expect("a frame");
        let fields = &objects.metadata_part().decoded.skip_fields;
        let payloads = frame_payloads(fields, SparseReading::Measured, true);
        let none = frame_payloads(&[], SparseReading::Measured, true);
        for (plays, last, others, ends) in [
            (true, ChannelLoc::R, false, false),
            (true, ChannelLoc::Cs, false, true),
            (false, ChannelLoc::R, false, true),
            // channels the programme does not have, played as they are coded
            (true, ChannelLoc::R, true, false),
            (true, ChannelLoc::C, true, true),
        ] {
            flat.layout.channels[1] = last;
            flat.layout_changed = others;
            let mut watch = JocWatch::new(plays);
            assert!(watch.take(&objects, &payloads).2.is_none());
            let (group, change, stop) = watch.take(&flat, &none);
            assert_eq!((group, change), (JocGroup::Channels, Some(JocChange::Ends)));
            assert_eq!(
                matches!(stop, Some(Stop::Ends(_))),
                ends,
                "{plays} {last:?}"
            );
            // and the one after it, where the channels are others only there
            flat.layout_changed = false;
            let goes_on = !ends;
            if goes_on {
                assert!(watch.take(&flat, &none).2.is_none());
                flat.layout_changed = true;
                flat.layout.channels[1] = ChannelLoc::C;
                assert!(matches!(watch.take(&flat, &none).2, Some(Stop::Ends(_))));
            }
        }
    }

    /// From the gain of the frame before to the gain of the frame, a 256th of
    /// the way a sample, and there from the 256th sample on. Read off the
    /// output of Dolby's decoder in steps of 16 samples
    /// (`docs/audit/evidence/engine-round-2026-11`).
    #[test]
    fn the_clip_gain_goes_to_its_new_value_in_a_straight_line_over_the_first_block() {
        assert_eq!(CLIP_GAIN_RAMP, 256);
        for (before, after) in [(1.0, 1.5), (2.375, 1.0), (1.031_25, 1.062_5)] {
            let step = (after - before) / 256.0;
            assert_eq!(clip_gain_at(before, after, 0), before);
            assert_eq!(clip_gain_at(before, after, 1), before + step);
            assert_eq!(clip_gain_at(before, after, 64), before + 64.0 * step);
            assert_eq!(clip_gain_at(before, after, 255), before + 255.0 * step);
            for at in [256, 257, 1535, 100_000] {
                assert_eq!(clip_gain_at(before, after, at), after, "sample {at}");
            }
        }
        // a gain that does not change is that gain, to the last bit
        for at in 0..300 {
            assert_eq!(clip_gain_at(1.1, 1.1, at), 1.1, "sample {at}");
            assert_eq!(clip_gain_at(1.0, 1.0, at), 1.0, "sample {at}");
        }
    }

    /// The clip gain a JOC payload carries is what the encoder divided the
    /// downmix by, the LFE with it. It is put back where Dolby's decoder puts
    /// it back: on the downmix as the core decodes it, before the objects are
    /// made of it, going from the gain of the frame before to the gain of the
    /// frame over the first 256 samples the frame decodes to. So the LFE is
    /// the LFE times that gain sample for sample, and the objects are the
    /// objects of the same stream without a gain whose downmix was that much
    /// louder. Switched off, the gain of the payload changes nothing.
    #[test]
    fn the_clip_gain_of_a_payload_is_put_back_into_the_downmix_the_objects_are_made_of() {
        let groups = fixture_groups(6);
        let payloads = |group: &ProgramFrame| {
            frame_payloads(
                &group.metadata_part().decoded.skip_fields,
                SparseReading::Measured,
                true,
            )
        };
        let first = payloads(&groups[0]);
        let header = first.joc.as_ref().expect("a JOC payload").header();
        let program = Program::from_oamd(&first.oamd[0].oamd);
        let pipeline = |clip_gain: bool| {
            Pipeline::new(
                &header,
                &program,
                &groups[0].layout.channels,
                clip_gain,
                false,
                SteepReading::Measured,
                &JocOverrides::default(),
                &mut std::io::sink(),
            )
            .expect("a pipeline")
        };
        let (mut plain, mut gained, mut switched_off, mut louder_downmix) = (
            pipeline(true),
            pipeline(true),
            pipeline(false),
            pipeline(true),
        );
        // none for two frames, one and a half for two, two for the last two
        let gains = [1.0, 1.0, 1.5, 1.5, 2.0, 2.0];
        let frame_len = groups[0].samples();
        let mut before = 1.0;
        for (group, &gain) in groups.iter().zip(&gains) {
            let joc = payloads(group).joc.expect("a JOC payload");
            assert!((joc.clipgain - 1.0).abs() < 1e-12);
            assert_eq!(group.samples(), frame_len);
            let with_gain = Joc {
                clipgain: gain,
                ..joc.clone()
            };
            // the LFE of the fixture is silent: a ramp stands in for it
            let lfe = group
                .layout
                .channels
                .iter()
                .position(|c| *c == ChannelLoc::Lfe)
                .expect("an LFE");
            let ramp: Vec<f32> = (0..group.samples())
                .map(|i| (i as f32 - 700.0) / 4096.0)
                .collect();
            let channels: Vec<&[f32]> = (0..group.channels())
                .map(|i| {
                    if i == lfe {
                        &ramp[..]
                    } else {
                        group.channel(i)
                    }
                })
                .collect();
            // the same downmix with the gain in it already
            let louder: Vec<Vec<f32>> = channels
                .iter()
                .map(|c| {
                    c.iter()
                        .enumerate()
                        .map(|(i, &v)| (f64::from(v) * clip_gain_at(before, gain, i)) as f32)
                        .collect()
                })
                .collect();
            let louder: Vec<&[f32]> = louder.iter().map(Vec::as_slice).collect();
            plain.frame(&channels, Some(&joc));
            gained.frame(&channels, Some(&with_gain));
            switched_off.frame(&channels, Some(&with_gain));
            louder_downmix.frame(&louder, Some(&joc));
            before = gain;
        }
        // an object and a channel of the core both carry signal
        let mut loud = [false, false];
        for (e, (with, without)) in gained.queues.iter().zip(&plain.queues).enumerate() {
            assert_eq!(with.len(), without.len(), "element {e}");
            assert!(with.len() > 4000, "element {e}: {} samples", with.len());
            let of_the_core = matches!(plain.sources[e], Source::Core(_));
            if of_the_core {
                // sample n of the queue is sample n + 256 of what the core decoded
                for (n, (a, b)) in with.iter().zip(without).enumerate() {
                    let at = n + DECODER_DELAY;
                    let (frame, i) = (at / frame_len, at % frame_len);
                    let before = if frame == 0 { 1.0 } else { gains[frame - 1] };
                    assert_eq!(
                        *a,
                        *b * clip_gain_at(before, gains[frame], i),
                        "element {e}, sample {n}"
                    );
                }
            } else {
                // the downmix given to the other pipeline was rounded to 32 bits
                let made_louder = &louder_downmix.queues[e];
                let peak = made_louder.iter().fold(1e-3f64, |m, v| m.max(v.abs()));
                for (n, (a, b)) in with.iter().zip(made_louder).enumerate() {
                    assert!(
                        (a - b).abs() <= 1e-6 * peak,
                        "element {e}, sample {n}: {a} against {b}"
                    );
                }
                // where the gain has been two for longer than the banks
                // remember, an object is twice what it is without it, and
                // twice is exact
                let settled = with.len() - 128;
                for (n, (a, b)) in with.iter().zip(without).enumerate().skip(settled) {
                    assert_eq!(*a, *b * 2.0, "element {e}, sample {n}");
                }
            }
            loud[usize::from(of_the_core)] |= without.iter().any(|v| *v != 0.0);
        }
        assert_eq!(loud, [true, true]);
        assert_eq!(switched_off.queues, plain.queues);
    }

    /// Round 8, WP1: `--joc-compat` reaches the pipeline as the three rules
    /// of its mode and nothing else. On the fixture with a splice (frame 3)
    /// and a gap (frame 6) written into its counter, a pipeline told
    /// `JocCompat::Dolby` decodes as one given the three rules of that mode
    /// by hand, and one told `JocCompat::Standard` as one told nothing; and
    /// each of the three rules changes the objects there, so a mode that
    /// dropped one would show. The nine frames are taken from the middle of
    /// the fixture, where its first frame carries a signal.
    #[test]
    fn set_compat_gives_the_pipeline_the_three_rules_of_the_mode() {
        let groups = fixture_groups(39).split_off(30);
        let payloads = |group: &ProgramFrame| {
            frame_payloads(
                &group.metadata_part().decoded.skip_fields,
                SparseReading::Measured,
                true,
            )
        };
        let first = payloads(&groups[0]);
        let header = first.joc.as_ref().expect("a JOC payload").header();
        let program = Program::from_oamd(&first.oamd[0].oamd);
        let counts = [0u16, 1, 2, 0, 1, 2, 9, 10, 11];
        let decode = |set: &dyn Fn(&mut Pipeline)| {
            let mut pl = Pipeline::new(
                &header,
                &program,
                &groups[0].layout.channels,
                true,
                false,
                SteepReading::Measured,
                &JocOverrides::default(),
                &mut std::io::sink(),
            )
            .expect("a pipeline");
            set(&mut pl);
            for (group, &seq_count) in groups.iter().zip(&counts) {
                let joc = Joc {
                    seq_count,
                    ..payloads(group).joc.expect("a JOC payload")
                };
                let channels: Vec<&[f32]> =
                    (0..group.channels()).map(|i| group.channel(i)).collect();
                pl.frame(&channels, Some(&joc));
            }
            assert_eq!((pl.splices, pl.seq_gaps), (1, 1));
            pl.queues
        };
        let by_hand = |first_frame, splice, gap| {
            decode(&move |pl: &mut Pipeline| {
                pl.joc.set_first_frame(first_frame);
                pl.splice = splice;
                pl.gap = gap;
            })
        };
        let told = |compat| decode(&move |pl: &mut Pipeline| pl.set_compat(compat));
        let dolby = told(JocCompat::Dolby);
        assert!(
            dolby
                == by_hand(
                    FirstFrame::OwnMatrix,
                    SpliceRule::MuteKeepOwn,
                    GapRule::ResetRamp
                ),
            "dolby"
        );
        let unmuted = told(JocCompat::DolbyUnmuted);
        assert!(
            unmuted
                == by_hand(
                    FirstFrame::OwnMatrix,
                    SpliceRule::ResetRamp,
                    GapRule::ResetRamp
                ),
            "dolby-unmuted"
        );
        assert!(
            unmuted != dolby,
            "dolby-unmuted is dolby but for the splice"
        );
        let standard = told(JocCompat::Standard);
        assert!(standard == decode(&|_: &mut Pipeline| {}), "standard");
        assert!(
            standard == by_hand(FirstFrame::Printed, SpliceRule::ResetRamp, GapRule::Ignore),
            "standard by hand"
        );
        for (rule, other) in [
            (
                "the first frame",
                by_hand(
                    FirstFrame::Printed,
                    SpliceRule::MuteKeepOwn,
                    GapRule::ResetRamp,
                ),
            ),
            (
                "the splice",
                by_hand(
                    FirstFrame::OwnMatrix,
                    SpliceRule::ResetRamp,
                    GapRule::ResetRamp,
                ),
            ),
            (
                "the gap",
                by_hand(
                    FirstFrame::OwnMatrix,
                    SpliceRule::MuteKeepOwn,
                    GapRule::Ignore,
                ),
            ),
        ] {
            assert!(dolby != other, "{rule} rule changes nothing here");
        }
    }

    /// A frame that comes without a JOC payload is given the gain of the frame
    /// before, and does not go back to none on the way.
    #[test]
    fn a_frame_without_a_payload_keeps_the_clip_gain_of_the_frame_before() {
        let groups = fixture_groups(3);
        let payloads = |group: &ProgramFrame| {
            frame_payloads(
                &group.metadata_part().decoded.skip_fields,
                SparseReading::Measured,
                true,
            )
        };
        let first = payloads(&groups[0]);
        let header = first.joc.as_ref().expect("a JOC payload").header();
        let program = Program::from_oamd(&first.oamd[0].oamd);
        let mut pipeline = Pipeline::new(
            &header,
            &program,
            &groups[0].layout.channels,
            true,
            false,
            SteepReading::Measured,
            &JocOverrides::default(),
            &mut std::io::sink(),
        )
        .expect("a pipeline");
        let lfe = groups[0]
            .layout
            .channels
            .iter()
            .position(|c| *c == ChannelLoc::Lfe)
            .expect("an LFE");
        let frame_len = groups[0].samples();
        let level = vec![0.25f32; frame_len];
        for (n, group) in groups.iter().enumerate() {
            let joc = payloads(group).joc.expect("a JOC payload");
            let with_gain = Joc {
                clipgain: 1.5,
                ..joc
            };
            let channels: Vec<&[f32]> = (0..group.channels())
                .map(|i| {
                    if i == lfe {
                        &level[..]
                    } else {
                        group.channel(i)
                    }
                })
                .collect();
            // the first frame brings the gain, the two after bring nothing
            pipeline.frame(&channels, (n == 0).then_some(&with_gain));
        }
        let e = pipeline
            .sources
            .iter()
            .position(|s| matches!(s, Source::Core(_)))
            .expect("the LFE");
        let queue = &pipeline.queues[e];
        assert_eq!(queue.len(), 3 * frame_len - DECODER_DELAY);
        // the first 256 samples of the first frame are the delay of the decoder
        // and the gain is there by the time they are past
        assert!(
            queue.iter().all(|v| *v == 0.25 * 1.5),
            "{:?}",
            queue.iter().take(4).collect::<Vec<_>>()
        );
    }

    /// What the banks still hold when the last frame is in comes out with
    /// the gain of that frame like everything before it: the gain went into
    /// the downmix, and the tail is made of the downmix. It came out without
    /// the gain while the gain was put on what left the decoder frame by
    /// frame, which the tail does not.
    #[test]
    fn what_the_banks_give_out_after_the_last_frame_has_its_clip_gain() {
        let groups = fixture_groups(4);
        let payloads = |group: &ProgramFrame| {
            frame_payloads(
                &group.metadata_part().decoded.skip_fields,
                SparseReading::Measured,
                true,
            )
        };
        let first = payloads(&groups[0]);
        let header = first.joc.as_ref().expect("a JOC payload").header();
        let program = Program::from_oamd(&first.oamd[0].oamd);
        let pipeline = || {
            Pipeline::new(
                &header,
                &program,
                &groups[0].layout.channels,
                true,
                false,
                SteepReading::Measured,
                &JocOverrides::default(),
                &mut std::io::sink(),
            )
            .expect("a pipeline")
        };
        let (mut plain, mut gained) = (pipeline(), pipeline());
        for group in &groups {
            let joc = payloads(group).joc.expect("a JOC payload");
            let doubled = Joc {
                clipgain: 2.0,
                ..joc.clone()
            };
            let channels: Vec<&[f32]> = (0..group.channels()).map(|i| group.channel(i)).collect();
            plain.frame(&channels, Some(&joc));
            gained.frame(&channels, Some(&doubled));
        }
        let before_the_tail: Vec<usize> = plain.queues.iter().map(VecDeque::len).collect();
        plain.flush();
        gained.flush();
        let mut objects = 0;
        for (e, (with, without)) in gained.queues.iter().zip(&plain.queues).enumerate() {
            if matches!(plain.sources[e], Source::Core(_)) {
                continue;
            }
            assert!(without.len() > before_the_tail[e] + 1000, "element {e}");
            let tail = without.iter().skip(before_the_tail[e]);
            if tail.clone().all(|v| *v == 0.0) {
                continue;
            }
            objects += 1;
            // the gain is two from the 256th sample of the first frame, which is
            // long past: twice, and twice is exact
            for (n, (a, b)) in with
                .iter()
                .zip(without)
                .enumerate()
                .skip(before_the_tail[e])
            {
                assert_eq!(*a, *b * 2.0, "element {e}, sample {n}");
            }
        }
        assert!(objects >= 2, "only {objects} objects had a tail to show");
    }

    /// With four objects or more and no tap, a frame's objects are shared
    /// with the helpers. Every object has its own bank and its own queue, so
    /// the split changes nothing: the samples are those of the one-thread
    /// path a tap takes, bit for bit, frames without a payload and the tail
    /// included, and where the system gives no helper.
    #[test]
    fn the_objects_shared_with_the_helpers_come_out_as_made_on_one() {
        struct Deaf;
        impl JocTap for Deaf {
            fn slot(&mut self, _: &TapSlot<'_>) {}
        }
        let groups = fixture_groups(6);
        let payloads = |group: &ProgramFrame| {
            frame_payloads(
                &group.metadata_part().decoded.skip_fields,
                SparseReading::Measured,
                true,
            )
        };
        let first = payloads(&groups[0]);
        let header = first.joc.as_ref().expect("a JOC payload").header();
        let program = Program::from_oamd(&first.oamd[0].oamd);
        let pipeline = || {
            Pipeline::new(
                &header,
                &program,
                &groups[0].layout.channels,
                true,
                false,
                SteepReading::Measured,
                &JocOverrides::default(),
                &mut std::io::sink(),
            )
            .expect("a pipeline")
        };
        let (mut shared, mut unhelped, mut alone) = (pipeline(), pipeline(), pipeline());
        assert!(shared.synthesis.len() >= OBJECTS_TO_SHARE);
        unhelped.helpers = Some(Helpers::start(no_thread));
        for (i, group) in groups.iter().enumerate() {
            // every third frame has lost its payload
            let joc = payloads(group).joc.filter(|_| i % 3 != 2);
            let channels: Vec<&[f32]> = (0..group.channels()).map(|i| group.channel(i)).collect();
            shared.frame(&channels, joc.as_ref());
            unhelped.frame(&channels, joc.as_ref());
            alone.frame_tapped(&channels, joc.as_ref(), Some(&mut Deaf));
        }
        shared.flush();
        unhelped.flush();
        alone.flush_tapped(Some(&mut Deaf));
        assert_eq!(unhelped.queues, shared.queues);
        let mut loud = 0;
        for (e, (a, b)) in shared.queues.iter().zip(&alone.queues).enumerate() {
            assert_eq!(a.len(), b.len(), "element {e}");
            for (n, (x, y)) in a.iter().zip(b).enumerate() {
                assert_eq!(x.to_bits(), y.to_bits(), "element {e}, sample {n}");
            }
            loud += usize::from(a.iter().any(|v| *v != 0.0));
        }
        assert!(
            loud >= OBJECTS_TO_SHARE,
            "only {loud} elements carry signal"
        );
    }

    /// The first bytes of a stream, and then what `after` gives.
    struct Until<F>(io::Cursor<Vec<u8>>, F);
    impl<F: FnMut(&mut [u8]) -> io::Result<usize>> io::Read for Until<F> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            match self.0.read(to)? {
                0 => (self.1)(to),
                n => Ok(n),
            }
        }
    }

    fn fixture_bytes() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        ))
        .expect("the fixture")
    }

    /// What a damaged stream may be cut under.
    const POLICIES: [OnCrcError; 2] = [OnCrcError::Conceal, OnCrcError::Decode];

    /// The first `groups` of the fixture and zeros past the head a source
    /// holds; then what `after` gives.
    fn groups_then(
        groups: usize,
        after: impl FnMut(&mut [u8]) -> io::Result<usize> + Send + 'static,
    ) -> crate::source::Source {
        let mut bytes = fixture_bytes();
        // the sync word of one more, without which the last is none
        bytes.truncate(groups * 1792 + 2);
        bytes.resize(100_000, 0);
        crate::source::Source::once("groups", Until(io::Cursor::new(bytes), after)).unwrap()
    }

    /// Channels alone behind more damage than is held of a stream read as it
    /// arrives are silent in a render, which says so in the words of a set; the
    /// same stream is read up to its objects where it can be read again.
    #[test]
    fn r22_p3_channels_a_render_has_as_silence_are_told() {
        let five = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3"
        ))
        .expect("the fixture");
        let one = &five[..five.len() / 12];
        let mut hurt = one.to_vec();
        hurt[one.len() - 3] ^= 1;
        // more than the unit tests hold
        let damaged = (1 << 19) / one.len() + 1;
        let objects = &fixture_bytes()[..8 * 1792];
        let dir = std::env::temp_dir().join(format!("oadec-r22-p3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for channels in [0, 3] {
            let bytes = [&hurt.repeat(damaged), &one.repeat(channels), objects].concat();
            let file = crate::source::Source::memory("file", bytes.clone());
            let pipe = crate::source::Source::once("pipe", io::Cursor::new(bytes)).unwrap();
            for (source, plays) in [(file, true), (pipe, false)] {
                let layout = oadec_render::layout("5.1").unwrap();
                let form = crate::output::PcmForm::of(crate::output::Container::Pcm);
                let options = Options {
                    render: Some(crate::render::RenderTo::speakers(layout, form)),
                    ..Options::default()
                };
                let mut said = Vec::new();
                let base = dir.join(source.name());
                let written = write(&source, &base, &options, &mut said).unwrap();
                written.findings().report(&mut said).unwrap();
                let said = String::from_utf8(said).unwrap();
                let silent = if plays { 0 } else { channels };
                assert_eq!(written.tally.silenced, silent as u64, "{said}");
                let told = format!("{silent} {SILENCED}");
                assert_eq!(said.contains(&told), silent > 0, "{said}");
                let told =
                    "JOC objects begin after channels alone; the time of the channels is silent";
                assert_eq!(said.contains(told), silent > 0, "{said}");
                let pcm = std::fs::read(&written.sink.shown).unwrap();
                // the channels behind the overlap with the damage before them
                let row = |group: usize| (group * 1536 + DECODER_DELAY) * 24;
                let upto = row(damaged + channels) - 2 * DECODER_DELAY * 24;
                let rows = pcm.get(row(damaged)..upto);
                let heard = rows.is_some_and(|rows| rows.iter().any(|&b| b != 0));
                assert_eq!(heard, plays && channels > 0, "{said}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What makes a thread the system refuses, for its stack.
    fn no_thread() -> Builder {
        Builder::new().stack_size(isize::MAX as usize)
    }

    /// Where the core is decoded in a test.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Core {
        Here,
        Ahead,
        AheadRefused,
    }

    /// [`decode_core`] over `source` under `policy`, where `on` says: what it
    /// gives, and the frames concealed whose header does not read.
    fn pass(
        source: &crate::source::Source,
        policy: OnCrcError,
        on: Core,
        frame_bytes: &mut u64,
        handle: &mut ToGroup<'_>,
    ) -> Result<((u64, u64), u64)> {
        let mut decoder =
            ProgramDecoder::new(oadec_eac3::Options::default()).with_crc_policy(policy);
        let mut core = |source: &crate::source::Source,
                        before_read: &mut BeforeRead<'_>,
                        group: &mut ToGroup<'_>| {
            decode_core(
                source,
                policy,
                &mut decoder,
                frame_bytes,
                &mut |_| None,
                before_read,
                group,
            )
        };
        let (sync_errors, skipped, _) = match on {
            Core::Here => core(source, &mut || Ok(()), handle),
            Core::Ahead => decode_ahead(Builder::new(), source, &mut core, handle),
            Core::AheadRefused => decode_ahead(no_thread(), source, &mut core, handle),
        }?;
        Ok(((sync_errors, skipped), decoder.headers_lost()))
    }

    /// What a watcher was told and what was handled, in order, with the
    /// thread each came on.
    type Log = Arc<Mutex<Vec<(std::thread::ThreadId, String)>>>;
    fn note(log: &Log, what: impl Into<String>) {
        let mut log = log.lock().unwrap();
        log.push((std::thread::current().id(), what.into()));
    }
    #[derive(Debug)]
    struct Probe(Log);
    struct ProbeWalk(Log);
    impl Watcher for Probe {
        fn begin(&self, what: &'static str, total: u64) -> Box<dyn Walk> {
            note(&self.0, format!("begin {what} {total}"));
            Box::new(ProbeWalk(Arc::clone(&self.0)))
        }
    }
    impl Walk for ProbeWalk {
        fn at(&mut self, done: u64) {
            note(&self.0, format!("at {done}"));
        }
        fn finish(&mut self, done: u64) {
            note(&self.0, format!("finish {done}"));
        }
    }
    impl Drop for ProbeWalk {
        fn drop(&mut self) {
            note(&self.0, "end");
        }
    }

    /// Gives what it is asked for a little at a time, and notes it.
    struct Told<R>(R, Log);
    impl<R: io::Read> io::Read for Told<R> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            note(&self.1, "read");
            let most = to.len().min(1000);
            self.0.read(&mut to[..most])
        }
    }

    /// The log of a pass over what `from` gives and what it ends on; `handle`
    /// fails on group `fail_at`. A group is noted with its samples, and with
    /// which of its frames are concealed and which have no header.
    fn logged(
        from: impl io::Read + Send + 'static,
        policy: OnCrcError,
        on: Core,
        fail_at: Option<u64>,
    ) -> (Vec<String>, String) {
        let log = Log::default();
        let source = crate::source::Source::once("s", Told(from, Arc::clone(&log)))
            .unwrap()
            .watched(Arc::new(Probe(Arc::clone(&log))));
        let mut frame_bytes = 0;
        let ended = catch_unwind(AssertUnwindSafe(|| {
            let mut handle = |frame: ProgramFrame| {
                let parts = frame.parts.iter().map(|part| {
                    let d = &part.decoded;
                    let mut heard = std::hash::DefaultHasher::new();
                    for sample in d.pcm.iter().flatten() {
                        std::hash::Hash::hash(&sample.to_bits(), &mut heard);
                    }
                    let heard = std::hash::Hasher::finish(&heard);
                    format!("{} {} {heard:x}", d.crc_concealed, d.header_lost)
                });
                let parts: Vec<_> = parts.collect();
                note(&log, format!("group {}: {parts:?}", frame.index));
                anyhow::ensure!(Some(frame.index) != fail_at, "handle failed");
                Ok(())
            };
            pass(&source, policy, on, &mut frame_bytes, &mut handle)
        }));
        let ended = match ended {
            Ok(Ok(ended)) => format!("{ended:?}, {frame_bytes} bytes"),
            Ok(Err(e)) => e.to_string(),
            Err(panic) => format!("panic: {:?}", panic.downcast_ref::<&str>()),
        };
        let log = log.lock().unwrap();
        let here = std::thread::current().id();
        assert!(log.iter().all(|(on, what)| *on == here || what == "read"));
        (log.iter().map(|(_, what)| what.clone()).collect(), ended)
    }

    /// Decoded ahead, the watcher is told what it is told on one thread and
    /// the groups are handled in the same places between, on the calling
    /// thread, and the source is read in the same places too: of a whole
    /// stream, a damaged one, one whose groups fail to be handled, and one
    /// whose reading ends in an error or a panic. So it is where the system
    /// gives no thread.
    #[test]
    fn a_pass_ahead_is_the_pass_of_one_thread_step_for_step() {
        type After = fn(&mut [u8]) -> io::Result<usize>;
        let whole = fixture_bytes();
        let mut damaged = whole.clone();
        damaged[30_000..33_000].fill(0x5A);
        damaged.splice(70_000..70_000, [0; 5000]);
        let ends: [(After, &str); 3] = [
            (|_| Ok(0), "bytes"),
            (
                |_| Err(io::Error::other("the disk is gone")),
                "the disk is gone",
            ),
            (
                |_| panic!("the reader panicked"),
                "panic: Some(\"the reader panicked\")",
            ),
        ];
        for (bytes, policy) in [
            (&whole, OnCrcError::Conceal),
            (&damaged, OnCrcError::Conceal),
            (&damaged, OnCrcError::Decode),
        ] {
            for (after, said) in ends {
                for fail_at in [None, Some(0), Some(20)] {
                    let pass = |on| {
                        let from = Until(io::Cursor::new(bytes.clone()), after);
                        logged(from, policy, on, fail_at)
                    };
                    let alone = pass(Core::Here);
                    assert!(alone.1.contains(fail_at.map_or(said, |_| "handle failed")));
                    assert!(alone.0.len() > 2);
                    assert_eq!(pass(Core::Ahead), alone);
                    assert_eq!(pass(Core::AheadRefused), alone);
                }
            }
        }
    }

    /// So it is of streams with frames whose headers do not read, which have
    /// their place among the groups: single ones, a burst, a dependent, a
    /// dependent that is not there, and the last of the stream.
    #[test]
    fn a_pass_ahead_has_the_lost_frames_where_one_thread_has_them() {
        const FRAME: usize = 1792;
        const CORE: usize = 2292;
        const PAIR: usize = CORE + 1804;
        let objects = fixture_bytes();
        let wide = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        ))
        .expect("the fixture");
        let without_sync = |stream: &[u8], places: &[usize]| {
            let mut stream = stream.to_vec();
            for &at in places {
                stream[at..at + 2].fill(0);
            }
            stream
        };
        let mut burst = objects.clone();
        burst[20 * FRAME + 700..23 * FRAME + 300].fill(0);
        let mut missing = wide.clone();
        missing.drain(20 * PAIR + CORE..21 * PAIR);
        let last = objects.len() - FRAME;
        for (what, stream, lost) in [
            ("two", without_sync(&objects, &[20 * FRAME, 31 * FRAME]), 2),
            ("a burst", burst, 4),
            ("a dependent", without_sync(&wide, &[20 * PAIR + CORE]), 1),
            ("no dependent", missing, 0),
            ("the last", without_sync(&objects, &[last]), 1),
        ] {
            for policy in POLICIES {
                for fail_at in [None, Some(20)] {
                    let pass = |on| logged(io::Cursor::new(stream.clone()), policy, on, fail_at);
                    let alone = pass(Core::Here);
                    let concealed = match policy {
                        OnCrcError::Conceal => lost,
                        OnCrcError::Decode => 0,
                    };
                    if fail_at.is_none() {
                        let ends = format!("), {concealed}), ");
                        assert!(alone.1.contains(&ends), "{what}, {policy:?}: {}", alone.1);
                    }
                    assert_eq!(pass(Core::Ahead), alone, "{what}, {policy:?}");
                }
            }
        }
    }

    /// What `handle` fails on ends the pass although the core decode has
    /// already met an error or a panic further on; where nothing fails, that
    /// error or panic ends it, after every group.
    #[test]
    fn a_failure_to_handle_a_group_comes_before_what_the_core_has_met() {
        for (panics, fails) in [(false, true), (true, true), (false, false), (true, false)] {
            let (met, wait) = channel();
            let mut groups = fixture_groups(GROUPS_AHEAD + 2).into_iter();
            let mut core = |_: &crate::source::Source,
                            _: &mut BeforeRead<'_>,
                            group: &mut ToGroup<'_>|
             -> Result<()> {
                for frame in groups.by_ref() {
                    group(frame)?;
                }
                met.send(()).unwrap();
                assert!(!panics, "the core panicked");
                bail!("the core failed")
            };
            let source = crate::source::Source::memory("m", [0; 8]);
            let mut handled = 0;
            let ended = catch_unwind(AssertUnwindSafe(|| {
                decode_ahead(Builder::new(), &source, &mut core, &mut |_| {
                    if handled == 0 {
                        wait.recv_timeout(std::time::Duration::from_secs(60))
                            .expect("the core goes on");
                    }
                    handled += 1;
                    anyhow::ensure!(!fails, "handle failed");
                    Ok(())
                })
            }));
            let said = match ended {
                Ok(ended) => ended.unwrap_err().to_string(),
                Err(panic) => (*panic.downcast_ref::<&str>().unwrap()).to_string(),
            };
            let (wanted, groups) = match (fails, panics) {
                (true, _) => ("handle failed", 1),
                (_, true) => ("the core panicked", GROUPS_AHEAD + 2),
                _ => ("the core failed", GROUPS_AHEAD + 2),
            };
            assert_eq!((said.as_str(), handled), (wanted, groups));
        }
    }

    /// Decoded ahead, a source is read as far as on one thread before a group
    /// is handled, however few groups are before a long stretch of none: no
    /// further than the read that gave the group. A pass that ends on the
    /// group, by an error or a panic, reads no more.
    #[test]
    fn a_source_is_read_no_further_ahead_of_a_group_than_on_one_thread() {
        const MOST: usize = 40;
        for (groups, policy) in (1..=9).flat_map(|n| POLICIES.map(|policy| (n, policy))) {
            for panics in [false, true] {
                let reads = |on: Core| {
                    let made = Arc::new(AtomicUsize::new(0));
                    let counted = Arc::clone(&made);
                    let source = groups_then(groups, move |to| {
                        to.fill(0);
                        Ok(if counted.fetch_add(1, Ordering::Relaxed) < MOST {
                            to.len()
                        } else {
                            0
                        })
                    });
                    let mut at_first = None;
                    let ended = catch_unwind(AssertUnwindSafe(|| {
                        pass(&source, policy, on, &mut 0, &mut |_| {
                            if on == Core::Ahead {
                                // time to read on, for a core that would
                                std::thread::sleep(std::time::Duration::from_millis(20));
                            }
                            at_first = Some(made.load(Ordering::Relaxed));
                            assert!(!panics, "handle panicked");
                            bail!("handle failed")
                        })
                    }));
                    assert_eq!(ended.is_err(), panics);
                    (at_first.expect("a group"), made.load(Ordering::Relaxed))
                };
                let alone = reads(Core::Here);
                // a group alone is given at the end of the stream
                assert_eq!(
                    alone.1 < 3,
                    groups > 1,
                    "{groups} groups, {policy:?}: {alone:?} reads"
                );
                assert_eq!(reads(Core::Ahead), alone, "{groups} groups, {policy:?}");
            }
        }
    }

    /// A pass that ends on a group stops the core decode within the groups
    /// that may be ahead, although no more is to be read.
    #[test]
    fn the_core_decode_stops_with_the_pass() {
        let source = crate::source::Source::memory("m", fixture_bytes());
        let mut decoder = ProgramDecoder::new(oadec_eac3::Options::default());
        let (mut taken, mut frame_bytes) = (0, 0);
        let mut core = |source: &crate::source::Source,
                        before_read: &mut BeforeRead<'_>,
                        group: &mut ToGroup<'_>| {
            let mut counted = |frame| {
                taken += 1;
                group(frame)
            };
            decode_core(
                source,
                OnCrcError::Conceal,
                &mut decoder,
                &mut frame_bytes,
                &mut |_| None,
                before_read,
                &mut counted,
            )
        };
        let ended = decode_ahead(Builder::new(), &source, &mut core, &mut |_| {
            bail!("handle failed")
        });
        assert_eq!(ended.unwrap_err().to_string(), "handle failed");
        assert!((1..=4 * GROUPS_AHEAD).contains(&taken), "{taken} groups");
        // which are fewer than there are
        assert!(fixture_groups(usize::MAX).len() > 4 * GROUPS_AHEAD);
    }

    /// A batch is handed over at a number of groups, of bytes held or of
    /// steps, whichever comes first.
    #[test]
    fn a_batch_ends_at_each_of_its_limits() {
        let mut groups = fixture_groups(GROUPS_AHEAD + 1).into_iter();
        let mut group = || Step::Group(Box::new(groups.next().expect("a group")));
        let (to, batches) = sync_channel(1);
        let mut ahead = Ahead::new(to, channel().1);
        for _ in 0..GROUPS_AHEAD {
            assert!(batches.try_recv().is_err());
            ahead.step(group()).unwrap();
        }
        assert_eq!(batches.try_recv().expect("the groups").len(), GROUPS_AHEAD);
        for done in 0..STEPS_AHEAD {
            assert!(batches.try_recv().is_err());
            ahead.step(Step::At(done as u64)).unwrap();
        }
        assert_eq!(batches.try_recv().expect("the steps").len(), STEPS_AHEAD);
        let last = group();
        let Step::Group(frame) = &last else {
            unreachable!()
        };
        ahead.held = BYTES_AHEAD - held_by(frame) - 1;
        ahead.step(Step::At(0)).unwrap();
        assert!(batches.try_recv().is_err());
        ahead.held += 1;
        ahead.step(last).unwrap();
        assert_eq!(batches.try_recv().expect("the bytes").len(), 2);
        assert_eq!((ahead.groups, ahead.held), (0, 0));
    }

    /// A stream read as it arrives is read by the thread that handles its
    /// groups, and no further than the group it is at. Only a regular file
    /// and bytes in memory are read ahead: a directory is opened by a path
    /// too, and tells a size, as a pipe may.
    #[test]
    fn a_stream_read_as_it_arrives_is_not_read_ahead() {
        let here = std::thread::current().id();
        for policy in POLICIES {
            let handled = Arc::new(AtomicUsize::new(0));
            let seen = Arc::clone(&handled);
            let source = groups_then(12, move |_| {
                assert_eq!(std::thread::current().id(), here);
                assert!(seen.load(Ordering::Relaxed) >= 11, "the groups before");
                Ok(0)
            });
            assert!(!source.is_at_hand());
            let mut decoder =
                ProgramDecoder::new(oadec_eac3::Options::default()).with_crc_policy(policy);
            decode_groups(
                &source,
                policy,
                &mut decoder,
                &mut 0,
                &mut |_| None,
                &mut |_| {
                    handled.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(handled.load(Ordering::Relaxed), 12);
        }
        assert!(crate::source::Source::memory("m", [0; 8]).is_at_hand());
        let named = |path| crate::source::Source::file(Path::new(path)).is_at_hand();
        assert!(named(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")));
        assert!(!named(concat!(env!("CARGO_MANIFEST_DIR"), "/src")));
        assert!(!named("no such file"));
        // a file is one whatever its length
        let name = format!("oadec-at-hand-{}", std::process::id());
        let empty = std::env::temp_dir().join(name);
        std::fs::write(&empty, []).unwrap();
        let at_hand = crate::source::Source::file(&empty).is_at_hand();
        std::fs::remove_file(&empty).unwrap();
        assert!(at_hand);
    }

    /// A helper the system does not give is done without.
    #[test]
    fn the_objects_are_shared_among_the_threads_there_are() {
        assert_eq!(Helpers::start(Builder::new).0.len(), OBJECT_HELPERS);
        assert!(Helpers::start(no_thread).0.is_empty());
        let asked = AtomicUsize::new(0);
        let one = Helpers::start(|| match asked.fetch_add(1, Ordering::Relaxed) {
            0 => Builder::new(),
            _ => no_thread(),
        });
        assert_eq!(one.0.len(), 1);
    }

    /// A panic of a helper goes on from the pipeline's thread.
    #[test]
    fn a_panic_of_a_helper_is_the_pipelines() {
        let mut helper = Helper::start(Builder::new()).unwrap();
        // an object the matrices do not have
        let frame = SharedFrame {
            joc: JocDecoder::new(1, 0),
            slots: vec![[Complex::default(); BANDS]],
            inputs: 1,
            objects: vec![Mutex::new(ObjectWork {
                bank: Box::new(Synthesis::new()),
                out: vec![0.0; BANDS],
            })],
            next: AtomicUsize::new(0),
        };
        helper.send(Arc::new(frame));
        let panic = catch_unwind(AssertUnwindSafe(|| helper.wait())).unwrap_err();
        let said = panic.downcast_ref::<String>().expect("a message");
        assert!(said.contains("index out of bounds"), "{said}");
    }

    /// The object path loses a frame's metadata when the substream declares the
    /// JOC extension and the frame carries no skip field at all: there is no
    /// container to read, so the matrices of the frame before hold. It returned
    /// an empty payload set without a word, and the delivery stayed clean
    /// (R7F1).
    #[test]
    fn a_frame_without_skip_fields_is_a_lost_container_where_joc_is_declared() {
        let lost = frame_payloads(&[], SparseReading::Measured, true);
        assert!(lost.container_failed, "the frame lost its container");
        assert!(lost.joc.is_none() && lost.oamd.is_empty());

        let plain = frame_payloads(&[], SparseReading::Measured, false);
        assert!(
            !plain.container_failed,
            "a frame of a stream that carries no EMDF has lost nothing"
        );
    }

    /// A JOC payload that parses but declares a byte its syntax never reaches
    /// went straight into the reconstruction, and the object output exited
    /// clean where `verify` and the PCM path exit 7. The mismatch is counted,
    /// and the payload is not used: neither its matrices nor its counter.
    #[test]
    fn the_object_path_counts_a_joc_payload_whose_declared_size_is_wrong() {
        let exact = joc_payload(0);
        let payloads = frame_payloads(&[emdf_with_joc(&exact)], SparseReading::Measured, true);
        assert!(payloads.joc.is_some(), "the payload parses");
        assert_eq!((payloads.errors, payloads.joc_size_mismatches), (0, 0));

        let mut long = exact;
        long.push(0);
        let payloads = frame_payloads(&[emdf_with_joc(&long)], SparseReading::Measured, true);
        assert!(
            payloads.joc.is_none() && payloads.joc_refused && payloads.joc_header().is_none(),
            "a payload that does not fit is not used"
        );
        assert!(payloads.joc_seq.payloads == 1 && !payloads.joc_seq.counts());
        assert_eq!(
            payloads.joc_size_mismatches, 1,
            "the trailing byte went unnoticed"
        );
    }

    /// Of two JOC payloads in a frame, where TS 103 420 (table 55) allows one,
    /// the first is used, as `emdf.payload_frequency` says; the last was. The
    /// other is still held to its size, and counted where it is reserved, as
    /// `verify` counts every one.
    #[test]
    fn the_first_of_two_joc_payloads_in_a_frame_is_used() {
        let (one, two) = (joc_payload(0), {
            // joc_seq_count_bits 7 with its first bit set: 519
            let mut other = joc_payload(0);
            other[2] |= 0x08;
            other
        });
        let seq = |fields: &[Vec<u8>]| {
            frame_payloads(fields, SparseReading::Measured, true)
                .joc
                .expect("a payload")
                .seq_count
        };
        let (a, b) = (emdf_with_joc(&one), emdf_with_joc(&two));
        assert_ne!(seq(std::slice::from_ref(&a)), seq(std::slice::from_ref(&b)));
        for (x, y) in [(&a, &b), (&b, &a)] {
            assert_eq!(
                seq(&[x.clone(), y.clone()]),
                seq(std::slice::from_ref(x)),
                "the first"
            );
        }
        // the first one is reserved: it stays the payload of the frame
        let reserved = emdf_with_joc(&joc_payload(5));
        let payloads = frame_payloads(
            &[reserved.clone(), a.clone()],
            SparseReading::Measured,
            true,
        );
        assert!(payloads.joc.is_none() && payloads.joc_reserved.is_some());
        assert_eq!(payloads.joc_reserved_ext, 1);
        let fields = [a.clone(), reserved.clone(), reserved];
        let payloads = frame_payloads(&fields, SparseReading::Measured, true);
        assert!(payloads.joc.is_some() && payloads.joc_reserved.is_none());
        assert_eq!(payloads.joc_reserved_ext, 2, "each is a fault");
        let mut long = two;
        long.push(0);
        let long = emdf_with_joc(&long);
        let payloads = frame_payloads(&[a.clone(), long.clone()], SparseReading::Measured, true);
        assert_eq!(payloads.joc_size_mismatches, 1);
        assert!(payloads.joc.is_some() && !payloads.joc_refused);
        // nor does another stand in for a first one that is refused
        let payloads = frame_payloads(&[long, a], SparseReading::Measured, true);
        assert_eq!(payloads.joc_size_mismatches, 1);
        assert!(payloads.joc.is_none() && payloads.joc_refused);
    }

    /// A frame whose skip fields hold no EMDF container that opens has lost its
    /// metadata. `verify` counts such a frame; the object path held the
    /// matrices of the frame before without a word and exited clean.
    #[test]
    fn a_frame_whose_container_does_not_open_is_counted() {
        let good = emdf_with_joc(&joc_payload(0));
        assert!(
            !frame_payloads(std::slice::from_ref(&good), SparseReading::Measured, true)
                .container_failed
        );
        let mut bad = good;
        // the declared length, one byte short of the syntax
        bad[3] = bad[3].wrapping_sub(1);
        let payloads = frame_payloads(&[bad], SparseReading::Measured, true);
        assert!(payloads.joc.is_none(), "nothing is read from it");
        assert!(payloads.container_failed, "and the frame says so");
        let tally = Tally {
            container_errors: 1,
            ..Tally::default()
        };
        let f = tally.findings(&oadec_eac3::ProgramStats::default(), &LossLedger::default());
        assert!(!f.is_clean(), "{f:?}");
    }

    /// A payload whose `joc_ext_config_idx` is reserved is not a parse error
    /// among the others: it is kept apart with its header, so the run can name
    /// it and a stream that opens with one can still start the pipeline, and
    /// its matrices are not used.
    #[test]
    fn a_reserved_joc_extension_is_kept_apart_with_its_header() {
        let payloads = frame_payloads(
            &[emdf_with_joc(&joc_payload(5))],
            SparseReading::Measured,
            true,
        );
        assert!(payloads.joc.is_none(), "its matrices must not be used");
        assert_eq!(payloads.errors, 0, "it is not counted as a parse error");
        let header = payloads.joc_reserved.expect("the reserved payload is kept");
        assert_eq!(
            (header.ext_config, header.num_channels, header.num_objects),
            (5, 5, 1)
        );

        let tally = Tally {
            joc_reserved_ext: 1,
            ..Tally::default()
        };
        let f = tally.findings(&oadec_eac3::ProgramStats::default(), &LossLedger::default());
        let shown = format!("{f:?}");
        assert!(
            !f.is_clean() && shown.contains("1 JOC payloads with a reserved joc_ext_config_idx"),
            "{shown}"
        );
    }

    /// And the count reaches the verdict.
    #[test]
    fn a_joc_size_mismatch_fails_the_object_output() {
        let tally = Tally {
            joc_size_mismatches: 1,
            ..Tally::default()
        };
        let f = tally.findings(&oadec_eac3::ProgramStats::default(), &LossLedger::default());
        let shown = format!("{f:?}");
        assert!(
            !f.is_clean() && shown.contains("1 JOC payloads whose declared size was wrong"),
            "{shown}"
        );
    }

    /// Downmix configurations 3 and 4 carry the 90-degree phase shift on Ls
    /// and Rs (table 47), and without an override that is what the carriers
    /// follow; `--joc-low-band` and `--joc-phase` change them, for measuring,
    /// and nothing else does.
    #[test]
    fn carries_follows_the_downmix_configuration_unless_overridden() {
        use Carry::{Flat, FlatAbove, Plain, Shifted};
        let minus = Shifted { plus: false };
        let none = JocOverrides::default();
        assert_eq!(
            carries(3, 5, false, &none),
            [Plain, Plain, Plain, minus, minus]
        );
        assert_eq!(carries(4, 7, false, &none)[3..5], [minus, minus]);
        assert_eq!(carries(0, 5, false, &none), [Plain; 5]);
        assert_eq!(carries(3, 5, true, &none)[3..5], [Flat { plus: false }; 2]);

        let low = |band| JocOverrides {
            low_band: Some(band),
            ..JocOverrides::default()
        };
        assert_eq!(
            carries(3, 5, false, &low(JocLowBand::Untouched))[3..5],
            [FlatAbove { plus: false }; 2]
        );
        assert_eq!(
            carries(3, 5, true, &low(JocLowBand::Untouched))[3],
            FlatAbove { plus: false },
            "untouched wins over --flat-quadrature, as the variable did"
        );
        assert_eq!(
            carries(3, 5, false, &low(JocLowBand::Filtered)),
            carries(3, 5, false, &none)
        );

        let phase = |spec: &str| JocOverrides {
            phase: Some(JocPhase::parse(spec).unwrap()),
            ..JocOverrides::default()
        };
        assert_eq!(carries(3, 5, false, &phase("none")), [Plain; 5]);
        assert_eq!(
            carries(0, 5, false, &phase("1,2:+")),
            [
                Plain,
                Shifted { plus: true },
                Shifted { plus: true },
                Plain,
                Plain
            ]
        );
        assert_eq!(
            carries(3, 5, false, &phase("4,9:-")),
            [Plain, Plain, Plain, Plain, minus],
            "a channel the downmix does not have is ignored"
        );
    }

    /// `--joc-phase` takes what `OADEC_JOC_PHASE` took, parses it once, and
    /// says what is wrong with anything else instead of reading it as "none".
    #[test]
    fn a_joc_phase_is_parsed_once_with_a_typed_error() {
        for spec in ["3,4:-", "1,2:+", "none"] {
            assert_eq!(JocPhase::parse(spec).unwrap().to_string(), spec);
        }
        assert_eq!(JocPhase::parse(" 3, 4 : - ").unwrap().to_string(), "3,4:-");
        assert_eq!(JocPhase::parse("3,4"), Err(JocPhaseError::NoSign));
        assert_eq!(JocPhase::parse(""), Err(JocPhaseError::NoSign));
        assert_eq!(
            JocPhase::parse("3,4:x"),
            Err(JocPhaseError::Sign("x".to_string()))
        );
        assert_eq!(
            JocPhase::parse("3,Ls:-"),
            Err(JocPhaseError::Channel("Ls".to_string()))
        );
    }

    /// `--joc-low-fir` reads a tap a line and says what is wrong with anything
    /// else: a line that is not two numbers, a count without a middle, an
    /// operator shorter than the hold the alignment needs.
    #[test]
    fn a_joc_low_fir_is_read_once_with_a_typed_error() {
        let lines = |n: usize| -> String { (0..n).map(|i| format!("{i} -0.5\n")).collect() };
        let fir = JocLowFir::parse("taps.txt", &lines(LOW_TAPS)).unwrap();
        assert_eq!(fir.taps.len(), LOW_TAPS);
        assert_eq!(fir.taps[3], Complex { re: 3.0, im: -0.5 });
        assert_eq!(fir.reach(), LOW_DELAY);
        assert_eq!(
            JocLowFir::parse("f", &lines(LOW_TAPS + 2)).unwrap().reach(),
            11
        );
        // exponents, tabs and empty lines are a matter of how it was written
        let spaced = format!("\n  1e-3\t-2.5E0  \n\n{}", lines(LOW_TAPS - 1));
        let fir = JocLowFir::parse("f", &spaced).unwrap();
        assert_eq!(
            fir.taps[0],
            Complex {
                re: 0.001,
                im: -2.5
            }
        );

        for (n, why) in [(LOW_TAPS + 1, "even"), (LOW_TAPS - 2, "short"), (0, "none")] {
            assert_eq!(
                JocLowFir::parse("f", &lines(n)),
                Err(JocLowFirError::Taps(n)),
                "{why}"
            );
        }
        for bad in ["1", "1 2 3", "1 x", "nan 0", "0 inf"] {
            let text = format!("{}{bad}\n", lines(4));
            assert_eq!(
                JocLowFir::parse("f", &text),
                Err(JocLowFirError::Line {
                    line: 5,
                    text: bad.to_string()
                }),
                "{bad:?}"
            );
        }
        assert_eq!(
            JocLowFirError::Taps(20).to_string(),
            "20 taps: an operator has an odd number of them, 21 or more"
        );
        assert_eq!(
            JocLowFirError::Line {
                line: 5,
                text: "1 x".to_string()
            }
            .to_string(),
            "line 5 is not a real part and an imaginary part: \"1 x\""
        );
        let missing = JocLowFir::read("no-such-directory/taps.txt").unwrap_err();
        assert!(
            matches!(&missing, JocLowFirError::Read { file, .. } if file == "no-such-directory/taps.txt"),
            "{missing:?}"
        );
        assert!(
            missing
                .to_string()
                .starts_with("cannot read no-such-directory/taps.txt: "),
            "{missing}"
        );
    }

    /// The matrices are held back by what the operator holds the samples back
    /// by beyond the measured alignment: by nothing with the operator there
    /// is, and by a slot for every pair of taps a longer one adds.
    #[test]
    fn the_matrices_follow_the_reach_of_the_operator() {
        let none = JocOverrides::default();
        assert_eq!(none.reach(), LOW_DELAY);
        assert_eq!(none.default_lag(), 0);
        let longer = |taps: usize| JocOverrides {
            low_fir: Some(JocLowFir::new("longer", vec![Complex::default(); taps]).unwrap()),
            ..JocOverrides::default()
        };
        assert_eq!(longer(LOW_TAPS).default_lag(), 0);
        assert_eq!(longer(LOW_TAPS + 2).reach(), LOW_DELAY + 1);
        assert_eq!(longer(LOW_TAPS + 2).default_lag(), 1);
        assert_eq!(longer(37).default_lag(), 18 - MATRIX_ALIGN);
        assert_eq!(
            longer(23).line().unwrap(),
            "measurement overrides: joc-low-fir longer (23 taps) \
             (default the 21 taps measured on the Dolby decoder)"
        );
        // the default a lag is announced against is the one in force
        let both = JocOverrides {
            lag: Some(4),
            ..longer(25)
        };
        assert!(
            both.line().unwrap().contains("joc-lag 4 (default 2); "),
            "{:?}",
            both.line()
        );
    }

    /// The object output weighs a frame that ends inside its own tail as the
    /// PCM path does: counted and printed, and not a fault
    /// (`docs/exit-codes.md`).
    #[test]
    fn a_tail_overrun_alone_does_not_fail_the_object_output() {
        let stats = oadec_eac3::ProgramStats::default();
        let losses = LossLedger::default();
        let tail = Tally {
            tail_overruns: 1,
            first_tail: Some(224),
            ..Tally::default()
        };
        let f = tail.findings(&stats, &losses);
        assert!(
            f.is_clean(),
            "the object output failed on a tail overrun alone: {f:?}"
        );
        let crc = Tally {
            tail_overruns: 1,
            crc_failures: 1,
            ..Tally::default()
        };
        assert!(
            !crc.findings(&stats, &losses).is_clean(),
            "a real fault beside it still fails"
        );
    }
}

/// Round 8: the fill of a hybrid-transform coupling channel, from the
/// options of an object decode to the programme decoder of its core.
#[cfg(test)]
mod r8_aht_coupling_fill {
    use super::*;

    /// The programme the object paths decode is programme 0 as it always
    /// was, with the fill asked for, and Dolby's where none is.
    #[test]
    fn the_core_of_an_object_decode_takes_the_fill_asked_for() {
        for fill in [
            oadec_eac3::frame::AhtCouplingFill::None,
            oadec_eac3::frame::AhtCouplingFill::Dolby,
        ] {
            let opts = Options {
                aht_coupling_fill: fill,
                ..Options::default()
            };
            let config = core_config(&opts);
            assert_eq!(config.aht_coupling_fill, fill);
            assert_eq!(
                oadec_eac3::ProgramConfig {
                    aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::Dolby,
                    ..config
                },
                oadec_eac3::ProgramConfig::default()
            );
            let decoder = ProgramDecoder::with_config(opts.core, config);
            assert_eq!(decoder.config().aht_coupling_fill, fill);
        }
        assert_eq!(
            core_config(&Options::default()).aht_coupling_fill,
            oadec_eac3::frame::AhtCouplingFill::Dolby
        );
    }
}
