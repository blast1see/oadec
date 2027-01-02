//! A read-only tap on the JOC object path, for measuring where the objects
//! part from those of the Dolby decoder.
//!
//! The Dolby decoder writes only PCM and refuses a rewritten JOC payload, so
//! nothing between its core decode and its objects can be read off it. What
//! can be read is every stage of this decoder: the downmix as the analysis
//! bank and the quadrature hand it to the matrix, the matrix each time slot
//! meets, and the objects the matrix makes before the synthesis bank. A tool
//! that fits Dolby's objects onto the first (`tools/joc_slot_error.py`) then
//! says, slot by slot and band by band, whether what is left is the matrix or
//! the core.
//!
//! The tap only reads. It is handed borrowed slices of the pipeline's own
//! buffers, one time slot at a time, on the thread that decodes; it changes
//! nothing the pipeline computes, and without a tap the object path is the
//! one it has always been. It is not part of [`super::JocOverrides`], which is
//! compared and defaulted as a value.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use oadec_emdf::joc::{Joc, MAX_CHANNELS, Slope};
use oadec_joc::{
    Analysis, BANDS, Carry, Complex, FirstFrame, GapRule, JocCompat, JocDecoder, SpliceRule,
};
use serde_json::{Value, json};

/// Measurement switches of a tapped decode, kept out of
/// [`super::JocOverrides`] until the command line carries them.
///
/// Every default is the decode without a tap; each switch changes the
/// objects only where it says (round 7, M7.1 and M7.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TapOptions {
    /// At a splice of the JOC sequence counter, clear the analysis,
    /// quadrature and synthesis banks as well as the matrix history
    /// (`--joc-reset-banks` once the command line has it). Off by default:
    /// the decode is then the one without a tap.
    pub reset_banks: bool,
    /// Where the interpolation of the first frame of the stream starts from
    /// ([`FirstFrame`]). [`FirstFrame::Printed`] by default: from the zero
    /// history of clause 6.6.5. A frame after a splice ramps from zero either
    /// way.
    pub first_frame: FirstFrame,
    /// What the clip gain of the first frame of the stream starts from
    /// ([`ClipGainStart`]). [`ClipGainStart::One`] by default. A frame after a
    /// splice starts from the gain of the frame before it either way.
    pub clip_gain_start: ClipGainStart,
    /// What a zero of the JOC sequence counter after the first frame does
    /// ([`SpliceRule`], clause 6.3.3.3). [`SpliceRule::ResetRamp`] by
    /// default, the decode; [`SpliceRule::MuteKeepOwn`] is what
    /// `--joc-compat dolby` does. The core and the LFE are left alone either
    /// way.
    pub splice: SpliceRule,
    /// What a JOC sequence counter that skips without a zero does
    /// ([`GapRule`]). [`GapRule::Ignore`] by default, the decode;
    /// [`GapRule::ResetRamp`] is what `--joc-compat dolby` does.
    pub gap: GapRule,
    /// Take a stream that begins with channels alone from its first frame on,
    /// as a render does and the object reader under
    /// [`crate::object_stream::ObjectStreamOptions::leading_channels`]. The
    /// frames before the first objects run through the banks without a
    /// matrix: they give their downmix and no object. The first objects then
    /// go on from there as in a render, with their own matrix and no ramp,
    /// whatever the three rules above say. Off by default: such a stream is
    /// refused, and every other decodes the same either way.
    pub leading_channels: bool,
}

impl TapOptions {
    /// The three rules of `compat` -- the first frame, a splice and a gap --
    /// and every other switch as the decode has it.
    /// `TapOptions::compat(JocCompat::Standard)` is `TapOptions::default()`.
    #[must_use]
    pub fn compat(compat: JocCompat) -> Self {
        Self {
            first_frame: compat.first_frame(),
            splice: compat.splice(),
            gap: compat.gap(),
            ..Self::default()
        }
    }
}

/// Takes `name` and the value after it out of `args`: `Ok(None)` when the
/// flag is not there, an error when it has no value or one `parse` refuses.
fn take<T>(
    args: &mut Vec<String>,
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Option<T>, String> {
    let Some(at) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    if at + 1 >= args.len() {
        return Err(format!("{name} needs a value"));
    }
    let value = args.remove(at + 1);
    args.remove(at);
    parse(&value)
        .map(Some)
        .ok_or_else(|| format!("{name}: {value:?} is not one of the values it takes"))
}

/// The switches of `examples/joc_tap.rs`, taken out of `args` wherever they
/// stand, and whether the core is dithered (`--no-dither` turns it off):
/// `--joc-compat standard|dolby|dolby-unmuted` sets the three rules of the
/// mode, and
/// `--splice reset-ramp|mute-keep-own`, `--gap ignore|reset-ramp`,
/// `--reset-banks`, `--first-frame-own`, `--clip-gain-own` and
/// `--leading-channels` change one each over it. What is left in `args` is the
/// stream and the directory.
///
/// # Errors
/// A switch without its value or with one it does not take, and anything
/// else that starts with `--` (the round 7 `--splice-mute` among it).
pub fn tap_args(args: &mut Vec<String>) -> Result<(TapOptions, bool), String> {
    let compat = take(args, "--joc-compat", |v| match v {
        "standard" => Some(JocCompat::Standard),
        "dolby" => Some(JocCompat::Dolby),
        "dolby-unmuted" => Some(JocCompat::DolbyUnmuted),
        _ => None,
    })?
    // a measurement is told what it measures: without --joc-compat the
    // standard's rules, whatever the decode's default (round 10)
    .unwrap_or(JocCompat::Standard);
    let splice = take(args, "--splice", |v| match v {
        "reset-ramp" => Some(SpliceRule::ResetRamp),
        "mute-keep-own" => Some(SpliceRule::MuteKeepOwn),
        _ => None,
    })?;
    let gap = take(args, "--gap", |v| match v {
        "ignore" => Some(GapRule::Ignore),
        "reset-ramp" => Some(GapRule::ResetRamp),
        _ => None,
    })?;
    let mut flag = |name: &str| {
        let had = args.iter().any(|a| a == name);
        args.retain(|a| a != name);
        had
    };
    let mut measure = TapOptions::compat(compat);
    measure.reset_banks = flag("--reset-banks");
    measure.leading_channels = flag("--leading-channels");
    if flag("--first-frame-own") {
        measure.first_frame = FirstFrame::OwnMatrix;
    }
    if flag("--clip-gain-own") {
        measure.clip_gain_start = ClipGainStart::OwnValue;
    }
    if let Some(splice) = splice {
        measure.splice = splice;
    }
    if let Some(gap) = gap {
        measure.gap = gap;
    }
    let dither = !flag("--no-dither");
    if let Some(unknown) = args.iter().find(|a| a.starts_with("--")) {
        // `--splice-mute` (round 7) was taken out in round 8 for `--splice`
        return Err(format!("{unknown} is not a switch of joc_tap"));
    }
    Ok((measure, dither))
}

/// What the clip gain of the first frame of a stream starts from.
///
/// The gain of a frame is reached over its first block from the gain of the
/// frame before (`clip_gain_at`); the first frame has none before it, and the
/// decode starts it from 1. The other choice starts it at the gain of the
/// frame itself, so the first block has no ramp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClipGainStart {
    /// From 1, as if the frame before had no gain (the decode).
    #[default]
    One,
    /// From the first frame's own `joc_clipgain`.
    OwnValue,
}

/// What a tap is told once, before the first time slot.
#[derive(Debug, Clone, PartialEq)]
pub struct TapStart {
    /// Sample rate.
    pub rate: u32,
    /// `joc_dmx_config_idx` of the first payload.
    pub dmx_config: u8,
    /// JOC downmix channels, in the order of table 47.
    pub channels: usize,
    /// JOC objects the payload declares.
    pub objects: usize,
    /// What each downmix channel carries into the quadrature.
    pub carry: Vec<Carry>,
    /// Time slots the matrices are held back by (`--joc-lag` or its default).
    pub lag: usize,
    /// Samples an object runs late by against the core it is made of: the
    /// decoder delay, the two banks and the hold of the low-band operator.
    pub object_delay: usize,
}

/// One time slot of the object path, as the pipeline has it.
///
/// Every slice is the pipeline's own buffer, borrowed for the call: a tap that
/// keeps anything copies it.
#[derive(Debug)]
pub struct TapSlot<'a> {
    /// Frames given to the pipeline before this one (0 for the first). The
    /// slots of the flush after the last frame carry the count of frames.
    pub frame: u64,
    /// Time slot within the frame.
    pub ts: usize,
    /// `joc_seq_count` of the frame's payload, `None` for a frame without one
    /// and for the flush.
    pub seq_count: Option<u16>,
    /// This frame's counter said the stream was spliced: a zero after the
    /// first frame (clause 6.3.3.3). What the splice did is
    /// [`TapOptions::splice`]: the matrix history forgotten before the
    /// frame's first slot, or the frame muted. A gap in the counter is not a
    /// splice, whatever [`TapOptions::gap`] does with it.
    pub reset: bool,
    /// The slot belongs to the zeros run through the banks after the last
    /// frame.
    pub flush: bool,
    /// The downmix after the analysis bank and the quadrature, `[ch][sb]`:
    /// what the matrix of this slot is applied to.
    pub downmix: &'a [[Complex; BANDS]],
    /// The objects the matrix makes of it, `[obj][sb]`, before synthesis.
    pub objects: &'a [[Complex; BANDS]],
    /// The frame's JOC payload as the decode read it, `None` for a frame
    /// without one and for the flush: what it codes of each object, its
    /// slope, data points and offsets, and which objects it does not carry.
    pub payload: Option<&'a Joc>,
    /// The decoder, for the matrix each object meets in this slot
    /// ([`TapSlot::matrix`]).
    pub(super) decoder: &'a JocDecoder,
    /// The clip gain the frame starts from: that of the frame before.
    pub clip_gain_before: f64,
    /// The clip gain of the frame, reached over its first block.
    pub clip_gain: f64,
}

impl TapSlot<'_> {
    /// The interpolated matrix object `obj` meets in this slot, `[ch][sb]`,
    /// after the lag has moved it against the subband samples: the one
    /// `objects[obj]` was made with. `None` outside the objects.
    #[must_use]
    pub fn matrix(&self, obj: usize) -> Option<&[[f64; BANDS]; MAX_CHANNELS]> {
        self.decoder.applied(obj, self.ts)
    }
}

/// What reads the object path a time slot at a time.
pub trait JocTap {
    /// Called once, before the first slot.
    fn start(&mut self, start: &TapStart) {
        let _ = start;
    }

    /// Called for every time slot the pipeline runs, the flush included, in
    /// order, after the matrix and before the synthesis bank.
    fn slot(&mut self, slot: &TapSlot<'_>);
}

/// A tap that writes every slot into the planes of a directory.
struct DirTap {
    downmix: BufWriter<File>,
    matrix: BufWriter<File>,
    objects: BufWriter<File>,
    start: Option<TapStart>,
    slots: Vec<Value>,
    /// What each frame's payload codes of each object ([`frame_objects`]),
    /// frame by frame.
    frame_objects: Vec<Value>,
    /// Whether the first frame's JOC payload was read, so that its matrices
    /// and its clip gain were used; `None` until its first slot. A payload
    /// refused for a reserved extension starts the pipeline with its header
    /// alone, and the first frame then holds the zero history.
    first_frame_read: Option<bool>,
    /// Time slots of the first frame, its flush aside.
    first_frame_slots: usize,
    error: Option<std::io::Error>,
}

fn plane(dir: &Path, name: &str) -> std::io::Result<BufWriter<File>> {
    Ok(BufWriter::with_capacity(
        1 << 20,
        File::create(dir.join(name))?,
    ))
}

fn put(w: &mut BufWriter<File>, v: f64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

impl DirTap {
    fn create(dir: &Path) -> std::io::Result<Self> {
        Ok(Self {
            downmix: plane(dir, "downmix.f64")?,
            matrix: plane(dir, "matrix.f64")?,
            objects: plane(dir, "objects.f64")?,
            start: None,
            slots: Vec::new(),
            frame_objects: Vec::new(),
            first_frame_read: None,
            first_frame_slots: 0,
            error: None,
        })
    }

    fn write_slot(&mut self, slot: &TapSlot<'_>) -> std::io::Result<()> {
        let Some(start) = self.start.as_ref() else {
            return Ok(());
        };
        for ch in slot.downmix.iter().take(start.channels) {
            for c in ch {
                put(&mut self.downmix, c.re)?;
                put(&mut self.downmix, c.im)?;
            }
        }
        for obj in 0..start.objects {
            let Some(m) = slot.matrix(obj) else {
                return Err(std::io::Error::other("an object without a matrix"));
            };
            for row in m.iter().take(start.channels) {
                for &v in row {
                    put(&mut self.matrix, v)?;
                }
            }
        }
        for obj in slot.objects.iter().take(start.objects) {
            for c in obj {
                put(&mut self.objects, c.re)?;
                put(&mut self.objects, c.im)?;
            }
        }
        self.slots.push(json!([
            slot.frame,
            slot.ts,
            slot.seq_count,
            slot.reset,
            slot.flush,
            slot.clip_gain_before,
            slot.clip_gain
        ]));
        Ok(())
    }
}

impl JocTap for DirTap {
    fn start(&mut self, start: &TapStart) {
        self.start = Some(start.clone());
    }

    fn slot(&mut self, slot: &TapSlot<'_>) {
        if slot.frame == 0 && !slot.flush {
            self.first_frame_slots += 1;
            self.first_frame_read
                .get_or_insert(slot.seq_count.is_some());
        }
        if slot.ts == 0
            && !slot.flush
            && let Some(start) = &self.start
        {
            self.frame_objects
                .push(frame_objects(slot.payload, start.objects));
        }
        if self.error.is_none()
            && let Err(e) = self.write_slot(slot)
        {
            self.error = Some(e);
        }
    }
}

/// The name of a first-frame rule in a dump and in the loss report.
pub(super) const fn first_frame_name(rule: FirstFrame) -> &'static str {
    match rule {
        FirstFrame::Printed => "printed",
        FirstFrame::OwnMatrix => "own-matrix",
    }
}

/// The name of a splice rule in a dump and in the loss report.
pub(super) const fn splice_name(rule: SpliceRule) -> &'static str {
    match rule {
        SpliceRule::ResetRamp => "reset-ramp",
        SpliceRule::MuteKeepOwn => "mute-keep-own",
    }
}

/// The name of a gap rule in a dump and in the loss report.
pub(super) const fn gap_name(rule: GapRule) -> &'static str {
    match rule {
        GapRule::Ignore => "ignore",
        GapRule::ResetRamp => "reset-ramp",
    }
}

/// What `payload` codes of each of `objects` objects, as `index.json` gives
/// it: `[slope, num_dpoints, offset_ts_0, offset_ts_1]` (the offsets one-based
/// as coded, zero for a smooth slope), `null` for an object the payload does
/// not carry (`b_joc_obj_present` 0), and `null` for the whole frame without
/// a payload. A frame ends on its last data point unless that is switched
/// to at a slot the frame never reaches, which these say.
fn frame_objects(payload: Option<&Joc>, objects: usize) -> Value {
    let Some(payload) = payload else {
        return Value::Null;
    };
    (0..objects)
        .map(|obj| match payload.objects.get(obj) {
            Some(Some(info)) => json!([
                match info.slope {
                    Slope::Smooth => "smooth",
                    Slope::Steep => "steep",
                },
                info.num_dpoints,
                info.offset_ts[0],
                info.offset_ts[1]
            ]),
            _ => Value::Null,
        })
        .collect()
}

fn interleaved(path: &Path, columns: &[&[f64]]) -> std::io::Result<()> {
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let n = columns.iter().map(|c| c.len()).min().unwrap_or(0);
    for i in 0..n {
        for c in columns {
            w.write_all(&c[i].to_le_bytes())?;
        }
    }
    w.flush()
}

/// Decodes the objects of an E-AC-3 JOC stream with a tap that writes what
/// the object path holds, time slot by time slot, into `dir`, for the
/// measuring tools (`tools/joc_slot_error.py`, `tools/joc_qmf_reference.py`).
///
/// `dir` must not hold files. It gets little-endian f64 planes and an
/// `index.json` that says what each holds and how it is shaped:
///
/// - `downmix.f64`: `[slot][ch][sb][re, im]`, after the analysis bank and the
///   quadrature: what the matrix of the slot is applied to;
/// - `matrix.f64`: `[slot][obj][ch][sb]`, the matrix each object meets;
/// - `objects.f64`: `[slot][obj][sb][re, im]`, before the synthesis bank;
/// - `pcm_objects.f64`: `[sample][obj]`, the objects as [`super::joc_pcm`]
///   gives them, aligned with the core;
/// - `pcm_core.f64`: `[sample][ch]`, the core decode of every programme
///   channel without the clip gain, the decoder delay dropped;
/// - `frame0.json`: `{"re", "im"}`, each `[ts][sb][obj]`: the first 24 time
///   slots of `pcm_objects` through an analysis bank of clause 7.2 of its
///   own, from object sample 0 with an empty history: what a tool holds a
///   Dolby decode of the same samples against, through the same bank. They
///   are the first frame only in a stream of six-block frames: `index.json`
///   gives the 24 as `frame0_slots` and the slots of the first frame as
///   `first_frame_slots`, and where those differ the 24 slots run into the
///   frames after it;
/// - `slots` in `index.json`: frame, slot, sequence counter, reset, flush and
///   the two clip gains of every slot; and the switches the decode ran with,
///   as they were asked for. Beside them, `first_frame_read` says whether the
///   first frame's JOC payload was read (one refused for a reserved extension
///   starts the pipeline with its header and is not), and
///   `first_frame_applied` and `clip_gain_start_applied` whether
///   [`FirstFrame::OwnMatrix`] and [`ClipGainStart::OwnValue`] were asked for
///   and had that payload to act on (the second also needs the clip gain to
///   be applied at all). A switch that did not act changed nothing. `splice`
///   (`reset-ramp` or `mute-keep-own`) and `gap` (`ignore` or `reset-ramp`)
///   name the rules of [`TapOptions::splice`] and [`TapOptions::gap`],
///   `splices` and `seq_gaps` count what they acted on. `frame_objects`
///   gives, frame by frame, what the payload codes of each object
///   (`frame_object_fields`: the slope, the number of data points and the two
///   offsets as coded), `null` for an object it does not carry and for a
///   frame without a payload, and `steep_reading` the reading of the steep
///   switch (`measured` or `as-printed`): together they say where a frame's
///   last slot is not its last data point. Under
///   [`TapOptions::leading_channels`], and only there, `leading_channels` is
///   true and `frames_before_objects` counts the frames before the first JOC
///   payload that was used: their matrices and objects are zero, and
///   `frame0.json` and the fields of the first frame are of them.
///
/// Slots run from the first slot of the first frame; an object sample `i` is
/// synthesis output sample `i + object_delay`. The decode is one of its own:
/// it writes no object output and changes none. It holds the objects and the
/// core of the whole stream as f64 until it has written them, some 8 bytes a
/// sample a channel and object: a dump is for a clip, not for a film. Where it
/// fails, the files it wrote are removed.
///
/// # Errors
/// A directory that holds files, a source that cannot be opened (by then: the
/// decode before this one may have read it), what [`super::joc_pcm`] refuses,
/// and what cannot be written into the directory.
pub fn tap_to_dir(
    source: &crate::source::Source,
    dir: &Path,
    opts: &crate::damf::Options,
    measure: TapOptions,
) -> Result<()> {
    check_tap_dir(dir)?;
    source
        .open()
        .with_context(|| format!("opening {}", source.name()))?;
    let made = !dir.exists();
    fs::create_dir_all(dir)?;
    let done = dump(source, dir, opts, measure);
    if done.is_err() {
        // nothing half written is left: the files of a dump, and the
        // directory where this call made it
        for name in FILES {
            let _ = fs::remove_file(dir.join(name));
        }
        if made {
            let _ = fs::remove_dir(dir);
        }
    }
    done
}

/// The files of a dump.
const FILES: [&str; 7] = [
    "downmix.f64",
    "matrix.f64",
    "objects.f64",
    "pcm_objects.f64",
    "pcm_core.f64",
    "frame0.json",
    "index.json",
];

/// Time slots of a frame, which `frame0.json` holds.
const FRAME_SLOTS: usize = 24;

/// One part, real or imaginary, of subband samples: `[ts][sb][obj]`.
type Plane = Vec<Vec<Vec<f64>>>;

/// The first [`FRAME_SLOTS`] slots of every object through an analysis bank
/// of its own: `(re, im)`.
fn first_frame_analysed(objects: &[Vec<f64>]) -> (Plane, Plane) {
    let mut re = vec![vec![vec![0.0; objects.len()]; BANDS]; FRAME_SLOTS];
    let mut im = re.clone();
    for (obj, x) in objects.iter().enumerate() {
        let mut bank = Analysis::new();
        let mut slot = [Complex::default(); BANDS];
        for ts in 0..FRAME_SLOTS {
            let chunk: [f64; BANDS] =
                std::array::from_fn(|i| x.get(ts * BANDS + i).copied().unwrap_or(0.0));
            bank.step(&chunk, &mut slot);
            for (sb, c) in slot.iter().enumerate() {
                re[ts][sb][obj] = c.re;
                im[ts][sb][obj] = c.im;
            }
        }
    }
    (re, im)
}

/// Whether a dump can go into `dir`: it holds no files, or is not there yet.
/// Asked before a decode whose dump follows it, so that the decode is not
/// made for a dump that is then refused.
///
/// # Errors
/// A directory that holds files, a path that is no directory, or one that
/// cannot be read.
pub fn check_tap_dir(dir: &Path) -> Result<()> {
    if dir.exists() && fs::read_dir(dir)?.next().is_some() {
        bail!(
            "{} holds files; a dump goes into an empty directory",
            dir.display()
        );
    }
    Ok(())
}

fn dump(
    source: &crate::source::Source,
    dir: &Path,
    opts: &crate::damf::Options,
    measure: TapOptions,
) -> Result<()> {
    let mut tap = DirTap::create(dir)?;
    let pcm = super::joc_pcm_tapped(source, opts, measure, &mut tap)?;
    if let Some(e) = tap.error.take() {
        return Err(e.into());
    }
    for w in [&mut tap.downmix, &mut tap.matrix, &mut tap.objects] {
        w.flush()?;
    }
    let objects: Vec<&[f64]> = pcm.objects.iter().map(Vec::as_slice).collect();
    interleaved(&dir.join("pcm_objects.f64"), &objects)?;
    let core: Vec<&[f64]> = pcm.core.iter().map(Vec::as_slice).collect();
    interleaved(&dir.join("pcm_core.f64"), &core)?;
    let (re, im) = first_frame_analysed(&pcm.objects);
    fs::write(
        dir.join("frame0.json"),
        serde_json::to_vec(&json!({"re": re, "im": im}))?,
    )?;
    let Some(start) = tap.start.as_ref() else {
        bail!("the stream gave the tap no JOC payload to start from");
    };
    let first_frame_read = tap.first_frame_read.unwrap_or(false);
    let mut index = json!({
        "what": "the JOC object path of oadec, slot by slot (eac3_objects::tap_to_dir)",
        "planes": {
            "downmix.f64": ["slot", "ch", "sb", "re_im"],
            "matrix.f64": ["slot", "obj", "ch", "sb"],
            "objects.f64": ["slot", "obj", "sb", "re_im"],
            "pcm_objects.f64": ["sample", "obj"],
            "pcm_core.f64": ["sample", "ch"],
            "frame0.json": ["ts", "sb", "obj"],
        },
        "rate": start.rate,
        "dmx_config": start.dmx_config,
        "channels": start.channels,
        "objects": start.objects,
        "carry": start.carry.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>(),
        "lag": start.lag,
        "object_delay": pcm.object_delay,
        "inputs": pcm.inputs,
        "core_channels": pcm.channels.iter().map(|c| c.name()).collect::<Vec<_>>(),
        "samples": pcm.objects.first().map_or(0, Vec::len),
        "frames": pcm.frames,
        "splices": pcm.splices,
        "reset_banks": measure.reset_banks,
        "first_frame": first_frame_name(measure.first_frame),
        "clip_gain_start": match measure.clip_gain_start {
            ClipGainStart::One => "one",
            ClipGainStart::OwnValue => "own-value",
        },
        "first_frame_read": first_frame_read,
        "first_frame_applied": first_frame_read && measure.first_frame == FirstFrame::OwnMatrix,
        "clip_gain_start_applied": first_frame_read
            && opts.clip_gain
            && measure.clip_gain_start == ClipGainStart::OwnValue,
        "frame0_slots": FRAME_SLOTS,
        "first_frame_slots": tap.first_frame_slots,
        "splice": splice_name(measure.splice),
        "gap": gap_name(measure.gap),
        "seq_gaps": pcm.seq_gaps,
        "steep_reading": if opts.steep_as_printed { "as-printed" } else { "measured" },
        "frame_object_fields": ["slope", "num_dpoints", "offset_ts_0", "offset_ts_1"],
        "frame_objects": tap.frame_objects,
        "dither": opts.core.dither,
        "slot_fields": ["frame", "ts", "seq_count", "reset", "flush", "clip_gain_before", "clip_gain"],
        "slots": tap.slots,
    });
    if measure.leading_channels {
        let frames = index["frame_objects"].as_array().into_iter().flatten();
        let before = frames.take_while(|frame| frame.is_null()).count();
        index["leading_channels"] = json!(true);
        index["frames_before_objects"] = json!(before);
    }
    fs::write(dir.join("index.json"), serde_json::to_vec(&index)?)?;
    Ok(())
}
