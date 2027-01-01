//! `oadec decode --render LAYOUT`: the object programme rendered to a
//! loudspeaker layout as it is decoded, in place of an object output.
//!
//! The decode and its metadata timeline are those of `--format damf`: the
//! element rows and the events a DAMF set would be written from go to
//! [`oadec_render::Renderer`] instead, a block at a time, and its loudspeaker
//! feeds to a 32-bit float WAVE file or raw samples. Nothing of the object
//! output reaches the disk, and memory does not grow with the stream. See
//! `docs/render.md`.
//!
//! `--render binaural` renders to a virtual 7.1.4 and folds it to the two
//! ears through the HRIR set `--hrir` names ([`oadec_render::binaural`]).

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oadec_emdf::oamd::{Gain, Oamd, TrimElement};
pub use oadec_render::Layout;
use oadec_render::binaural::{Binaural, BinauralOptions, Choice, SAME_ANGLE};
pub use oadec_render::binaural::{LFE_DB, VIRTUAL_LAYOUT, lfe_gain};
use oadec_render::renderer::BedDistributionLoss;
use oadec_render::{RenderError, RenderOptions, Renderer, SmallLayout, Trims, program_elements};
use oadec_spatial::program::{BLOCK_OFFSET_STEP, FIRST_OBJECT_ID, damf_position};
use oadec_spatial::{ElementState, Event, LossKind, LossLedger, Program, WarpMode};

use crate::decode::{PcmSink, WavSample, WavSpec};
use crate::hrir::Hrir;
use crate::output::{Clipping, PcmFile, PcmForm};

/// The timing of a TrueHD object render. E-AC-3 JOC uses stream timing in
/// either mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTiming {
    /// The stream's sample positions and ramp lengths.
    Stream,
    /// The timing measured on Dolby Reference Player at its default setting.
    Player,
}

impl RenderTiming {
    const DEFAULT: Self = Self::Player;

    /// Its name in `--render-timing` and in a report.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Player => "player",
        }
    }
}

/// What `--render` asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderTo {
    /// The loudspeaker layout; of a binaural render, the virtual one.
    pub layout: &'static Layout,
    /// How the feeds are written: the container (`--format`), the sample
    /// format (32-bit float unless `--sample-format` names another) and a
    /// file of each channel (`--split-mono`).
    pub form: PcmForm,
    /// A binaural render: the layout folded to two ears.
    pub binaural: Option<Arc<Headphones>>,
    /// The timing of a TrueHD render, [`RenderTiming::Player`] by default.
    pub timing: RenderTiming,
}

impl RenderTo {
    /// Whether the render follows a warp mode: a downmix to 5.1 or 2.0, and
    /// 5.1.2 and 5.1.4, whose surrounds the mode places or folds. The other
    /// layouts, the virtual 7.1.4 of a binaural render among them, pan alike in
    /// every mode; the position steps of `player` in 7.1.2 follow the mode the
    /// stream names by themselves (`RenderWriter::apply_payload`).
    #[must_use]
    pub fn follows_warp(&self) -> bool {
        downmixes(self.layout)
    }

    /// A render to the loudspeakers of `layout`.
    #[must_use]
    pub const fn speakers(layout: &'static Layout, form: PcmForm) -> Self {
        Self {
            layout,
            form,
            binaural: None,
            timing: RenderTiming::DEFAULT,
        }
    }

    /// A binaural render through `hrir`, the LFE at `lfe_db` (`None`: left
    /// out).
    #[must_use]
    pub fn binaural(hrir: Hrir, lfe_db: Option<f64>, form: PcmForm) -> Self {
        Self {
            layout: virtual_layout(),
            form,
            binaural: Some(Arc::new(Headphones { hrir, lfe_db })),
            timing: RenderTiming::DEFAULT,
        }
    }

    /// Whether the feeds are written as integers, which a sample above
    /// full scale does not fit.
    #[must_use]
    pub const fn integers(&self) -> bool {
        matches!(self.form.sample, Some(WavSample::Int24 | WavSample::Int32))
    }

    /// What the summary calls the render: the layout's name, or `binaural`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        if self.binaural.is_some() {
            "binaural"
        } else {
            self.layout.name
        }
    }
}

/// The layout a binaural render goes through.
#[must_use]
pub fn virtual_layout() -> &'static Layout {
    oadec_render::layout(VIRTUAL_LAYOUT).expect("the virtual layout is a layout")
}

/// What a binaural render folds through.
#[derive(Debug, Clone, PartialEq)]
pub struct Headphones {
    pub hrir: Hrir,
    /// The level of the LFE in both ears, in dB; `None` leaves it out.
    pub lfe_db: Option<f64>,
}

/// The angle, in degrees, between a virtual loudspeaker and the measured
/// direction it takes above which a binaural render warns: oadec's own
/// choice, no standard's.
pub const FAR_DIRECTION: f64 = 15.0;

/// Whether a choice is further off than [`FAR_DIRECTION`], by more than two
/// equal angles may be apart.
fn is_far(choice: &Choice) -> bool {
    choice.error > FAR_DIRECTION + SAME_ANGLE
}

/// The direction each virtual loudspeaker took, for the JSON report.
pub(crate) fn directions_report(choices: &[Choice]) -> serde_json::Value {
    let row = |c: &Choice| {
        serde_json::json!({
            "speaker": c.speaker,
            "azimuth": c.azimuth,
            "elevation": c.elevation,
            "measured_azimuth": c.measured.azimuth,
            "measured_elevation": c.measured.elevation,
            "degrees_off": c.error,
            "far": is_far(c),
        })
    };
    choices.iter().map(row).collect()
}

/// What `--render` names: a loudspeaker layout, or the two ears.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    Speakers(&'static Layout),
    Binaural,
}

/// File names a render writes, including the channel suffixes in mono mode.
#[must_use]
pub fn output_paths(
    base: &std::path::Path,
    target: Target,
    split: bool,
) -> Vec<std::path::PathBuf> {
    if !split {
        return vec![base.to_path_buf()];
    }
    let names = match target {
        Target::Binaural => vec!["L".to_string(), "R".to_string()],
        Target::Speakers(layout) => layout.names().iter().map(ToString::to_string).collect(),
    };
    crate::output::file_labels(&names, names.len())
        .iter()
        .map(|label| crate::output::mono_file(base, label))
        .collect()
}

/// The target called `name`: a layout, or `binaural`.
///
/// # Errors
/// A name that is neither, in words that list them.
pub fn target_named(name: &str) -> Result<Target, String> {
    if name == "binaural" {
        return Ok(Target::Binaural);
    }
    layout_named(name)
        .map(Target::Speakers)
        .map_err(|e| format!("{e}, and binaural"))
}

/// The layout called `name`, or the names there are.
///
/// # Errors
/// A name no layout has, in words that list them.
pub fn layout_named(name: &str) -> Result<&'static Layout, String> {
    oadec_render::layout(name).ok_or_else(|| {
        let names: Vec<&str> = oadec_render::LAYOUTS.iter().map(|l| l.name).collect();
        format!(
            "{name:?} is no layout the renderer knows; it knows {}",
            names.join(", ")
        )
    })
}

/// What a render of a stream without an object programme is told, ahead of
/// why it has none.
pub const NO_OBJECTS: &str = "--render renders an object programme (TrueHD presentation 3 with \
     Atmos, or E-AC-3 with JOC objects) and this stream carries none; decode its channels with \
     --format wav or pcm";

/// Whether a render to `layout` follows the warp mode
/// (`SmallLayout::for_warp_mode`), and not whether it is a downmix, as the
/// name has it from when the two were one: true of 5.1 and 2.0, the
/// downmixes the mode names, and of 5.1.2 and 5.1.4, whose surrounds the mode
/// places or folds; false of every other layout. It is
/// the rule [`RenderTo::follows_warp`] gives, for a caller that has the
/// layout and no render yet, as a command line that refuses `--warp-mode`
/// with the other layouts before it makes one.
#[must_use]
pub fn downmixes(layout: &Layout) -> bool {
    matches!(layout.name, "2.0" | "5.1") || moves_surrounds(layout)
}

/// Whether the surround pair of a render to `layout` is where the warp mode
/// puts it: at the back of the room under `normal`, as Dolby's render was
/// measured to have it, at the side under `warping`, or folded from 7.1.x.
fn moves_surrounds(layout: &Layout) -> bool {
    matches!(layout.name, "5.1.2" | "5.1.4")
}

/// Forgets the losses of a stream that a render to `to` does not have. The
/// warp mode selects routing for 2.0, 5.1, 5.1.2 and 5.1.4. Any other
/// layout, the virtual 7.1.4 of a binaural render among
/// them, does not use it, so what the stream says of it, or a change of it,
/// is not lost to it. The trims a stream carries are applied by every layout
/// that is trimmed and are of no use to one that is not (7.1.4, 9.1.6): they
/// are lost to none, and what a render leaves out of them it says itself
/// (`RenderWriter::note_payload`). Bed distribution has render-specific
/// findings from the routing decision, so discard the object-output loss.
pub(crate) fn forget_unused(to: &RenderTo, losses: &mut LossLedger) {
    losses.forget(LossKind::TrimConfigDropped);
    losses.forget(LossKind::BedDistributeDropped);
    if !downmixes(to.layout) {
        losses.forget(LossKind::WarpModeDropped);
    }
}

/// What a render to `layout`, which follows a warp mode, says of `mode`.
fn warp_said(layout: &Layout, mode: WarpMode) -> String {
    let name = mode.damf_name();
    if moves_surrounds(layout) {
        if matches!(mode, WarpMode::LoRo | WarpMode::ProLogicIIx) {
            let height = &layout.name[4..];
            return format!(
                "render: warp mode {name}, 7.1.{height} folded to {} (docs/render.md)",
                layout.name
            );
        }
        let at = if mode == WarpMode::Normal {
            "back"
        } else {
            "side"
        };
        return format!(
            "render: warp mode {name}, the surrounds of the {} panned at the {at} (docs/render.md)",
            layout.name
        );
    }
    let of = if layout.name == "2.0" {
        "the Lo/Ro of the 5.1"
    } else {
        "the 5.1"
    };
    format!("render: {of} of warp mode {name} (docs/render.md)")
}

/// Frames rendered at a time: the buffers are this long whatever the stream.
const BLOCK: usize = 4096;

const GRID: u64 = 32;
const _: () = assert!((BLOCK as u64).is_multiple_of(GRID));

/// TrueHD timing context kept alongside the event from the timeline.
#[derive(Clone, Copy)]
pub(crate) struct TrueHdEventTime {
    pub(crate) au_start: u64,
    pub(crate) first_block: bool,
    pub(crate) counted: bool,
}

/// The payload's first sample and, in TrueHD, the start of its access unit.
#[derive(Clone, Copy)]
pub(crate) struct PayloadTime {
    pub(crate) sample: u64,
    pub(crate) au_start: Option<u64>,
}

impl From<u64> for PayloadTime {
    fn from(sample: u64) -> Self {
        Self {
            sample,
            au_start: None,
        }
    }
}

fn round_to_grid(samples: u64) -> u64 {
    // Nearest multiple, with the half-way point rounded down.
    (samples + GRID / 2 - 1) / GRID * GRID
}

fn truehd_sample(au_start: u64, sample: u64) -> u64 {
    au_start / GRID * GRID + round_to_grid(sample - au_start)
}

fn motion_scale(rate: u32) -> u64 {
    match rate {
        44_100 | 48_000 => 1,
        88_200 | 96_000 => 2,
        _ => 0,
    }
}

/// What the decode tells of the objects, in its order.
enum Told {
    Anew(u64),
    Event(Event),
    Payload(Box<Oamd>, u64),
}

/// Full scale of the 24-bit element rows.
const SCALE: f32 = 1.0 / 8_388_608.0;

/// The renderer and the file it writes.
pub(crate) struct RenderWriter {
    renderer: Renderer,
    /// The ids of the elements the renderer has.
    ids: std::collections::BTreeSet<u32>,
    motion_scale: u64,
    /// The render is to loudspeakers and has the rate the position steps of
    /// `player` were measured at, 48 kHz.
    player_steps: bool,
    /// TrueHD payload settings, in effective sample order.
    payloads: VecDeque<(u64, Box<Oamd>)>,
    /// Where the objects begin anew, the last the renderer was told of.
    anew: Option<u64>,
    /// What was told behind a beginning that comes before that one is
    /// rendered: the renderer knows of one at a time.
    waiting: VecDeque<Told>,
    /// The fold to two ears of a binaural render, and what it folds through.
    binaural: Option<Box<(Binaural, Arc<Headphones>)>>,
    /// The two ears' frames of the last block.
    ears: Vec<f32>,
    /// Largest magnitude of a sample written.
    peak: f32,
    out: PcmFile,
    /// What the summary says was written: the output named, or the files of
    /// a split one as a pattern (`film.*.wav`).
    path: PathBuf,
    /// The feeds are written as integers.
    integers: bool,
    /// The dialogue level the presentation states, in dB; `None` where it was
    /// not told, and where it is the -31 dB a decoder levels to.
    dialogue_level: Option<i32>,
    /// Element samples of the frames not yet rendered, `elements` a frame.
    input: Vec<f32>,
    output: Vec<f32>,
    bytes: Vec<u8>,
    frames: u64,
    /// Output samples whose magnitude is above full scale.
    over: u64,
    isf_objects: usize,
    mode: Option<WarpMode>,
    events: u64,
    /// Events of elements the programme of the output does not have (a
    /// TrueHD major sync of fewer elements than its metadata), left out,
    /// and their ids.
    left_out: u64,
    left_out_ids: std::collections::BTreeSet<u32>,
    /// What the WAVE header could not say of the channels.
    mask_note: Option<String>,
    /// Changes of the trims of the programme, and those of them that carried
    /// what the layout does not apply, and what that was.
    trim_changes: u64,
    trims_unapplied: u64,
    unapplied: std::collections::BTreeSet<&'static str>,
    losses: LossLedger,
    /// Distribution requests awaiting the PCM block that contains their sample.
    pending_distribution: Vec<(u64, BedDistributionLoss)>,
}

impl RenderWriter {
    /// Opens `path` for a render of `program` at `rate`. `warp` is the mode
    /// the 5.1 and 2.0 downmixes and the surrounds of 5.1.2 and 5.1.4
    /// follow; `None` is read as warping.
    pub(crate) fn create(
        path: &Path,
        program: &Program,
        rate: u32,
        to: &RenderTo,
        warp: Option<WarpMode>,
    ) -> anyhow::Result<Self> {
        if program.elements() == 0 {
            anyhow::bail!(
                "render: the object programme has no element (no bed, no object); there is nothing to render"
            );
        }
        let options = RenderOptions {
            small: SmallLayout::for_warp_mode(warp),
            ..RenderOptions::default()
        };
        let renderer = Renderer::with_options(to.layout, &program_elements(program), options)?
            .with_initial_ramp();
        let binaural = match &to.binaural {
            Some(h) => {
                let fold = Binaural::new(
                    to.layout,
                    &h.hrir.set,
                    rate,
                    BinauralOptions { lfe_db: h.lfe_db },
                )
                .map_err(|e| anyhow::anyhow!("{}: {e}", h.hrir.name))?;
                Some(Box::new((fold, Arc::clone(h))))
            }
            None => None,
        };
        let mut out = PcmFile::create_for_blocks(path, to.form)?;
        let (channels, mask, names, masks) = if binaural.is_some() {
            // the two ears, as the front pair
            (
                2,
                0x3,
                vec!["L".to_string(), "R".to_string()],
                vec![0x1, 0x2],
            )
        } else {
            (
                u16::try_from(to.layout.channels()).expect("a layout has few channels"),
                to.layout.wave_mask().unwrap_or(0),
                to.layout.names().iter().map(ToString::to_string).collect(),
                to.layout
                    .speakers
                    .iter()
                    .map(|s| s.wave_bit().map_or(0, |b| 1 << b))
                    .collect(),
            )
        };
        out.channel_names(&names, &masks);
        // the files made before one that cannot be go with the error
        out.begin(WavSpec {
            channels,
            rate,
            mask,
            sample: WavSample::Float32,
        })
        .map_err(|e| crate::output::carrying(e.into(), out.given_up()))?;
        let unnamed: Vec<&str> = to
            .layout
            .speakers
            .iter()
            .filter(|s| s.wave_bit().is_none())
            .map(|s| s.name)
            .collect();
        let headed = to.form.container.states_the_channels();
        let mask_note = (headed && binaural.is_none() && !unnamed.is_empty()).then(|| {
            format!(
                "render: WAVE has no channel mask bit for {}; writing an unassigned mask{}",
                unnamed.join(", "),
                if to.form.split { " in their files" } else { "" }
            )
        });
        Ok(Self {
            renderer,
            ids: (0..program.elements())
                .filter_map(|index| program.element_id(index))
                .collect(),
            motion_scale: motion_scale(rate),
            player_steps: rate == 48_000 && to.binaural.is_none(),
            payloads: VecDeque::new(),
            anew: None,
            waiting: VecDeque::new(),
            binaural,
            ears: Vec::new(),
            peak: 0.0,
            out,
            path: if to.form.split {
                crate::output::mono_file(path, "*")
            } else {
                path.to_path_buf()
            },
            integers: to.integers(),
            dialogue_level: None,
            input: Vec::with_capacity(BLOCK * program.elements()),
            output: Vec::with_capacity(BLOCK * to.layout.channels()),
            bytes: Vec::with_capacity(BLOCK * to.layout.channels() * 4),
            frames: 0,
            over: 0,
            isf_objects: program.isf_objects,
            mode: to.follows_warp().then(|| warp.unwrap_or(WarpMode::Warping)),
            events: 0,
            left_out: 0,
            left_out_ids: std::collections::BTreeSet::new(),
            mask_note,
            trim_changes: 0,
            trims_unapplied: 0,
            unapplied: std::collections::BTreeSet::new(),
            losses: LossLedger::default(),
            pending_distribution: Vec::new(),
        })
    }

    /// Takes bed distribution and the trims of a payload on the render clock.
    /// On the TrueHD grid, later AUs can still supply earlier targets. Wait
    /// until the PCM block is ready before applying its payload settings.
    pub(crate) fn note_payload(&mut self, oamd: &Oamd, at: PayloadTime) {
        if let Some(au_start) = at.au_start {
            let sample = truehd_sample(au_start, at.sample);
            // Keep arrival order when a new setting falls before one still
            // waiting. A missing trim element lets the older trim carry on
            // from the same sample.
            for (at, _) in self.payloads.iter_mut().rev() {
                if *at <= sample {
                    break;
                }
                *at = sample;
            }
            self.payloads.push_back((sample, Box::new(oamd.clone())));
        } else if !self.waiting.is_empty() {
            let payload = Told::Payload(Box::new(oamd.clone()), at.sample);
            self.waiting.push_back(payload);
        } else {
            self.apply_payload(oamd, at.sample);
        }
    }

    /// Applies bed distribution and the trims of a payload from `at`, its
    /// first sample, for every object and every bed channel rendered as one,
    /// its events pushed already included; a payload without one keeps the
    /// trims before it. Called once the timeline has taken the payload. What
    /// the layout leaves out of them is counted, once per change. The warp
    /// mode beside the trims says from there on whether objects have the
    /// position steps of `player`, where the render has no mode of its own.
    fn apply_payload(&mut self, oamd: &Oamd, at: u64) {
        let distribution = self.renderer.set_bed_distribution(
            oamd.program.bed_chan_distribute,
            &oamd.program.beds,
            at,
        );
        if distribution != BedDistributionLoss::default() {
            self.pending_distribution
                .push((at.max(self.renderer.position()), distribution));
        }
        let Some(element) = oamd.trim_element() else {
            return;
        };
        if self.mode.is_none()
            && let Some(mode) = WarpMode::from_code(element.warp_mode)
        {
            self.renderer.set_player_warp(mode, at);
        }
        let trims = Trims::from_element(element);
        self.note_trim_bypasses(oamd, element, &trims, at);
        if &trims == self.renderer.trims() {
            return;
        }
        self.trim_changes += 1;
        let left = self.renderer.unapplied(&trims);
        if !left.is_empty() {
            self.trims_unapplied += 1;
            self.unapplied.extend(left);
        }
        self.renderer.set_trims(trims, at);
    }

    /// Keeps the earliest occurrence so a flag entirely beyond the written
    /// frames stays quiet, even when targets arrive out of sample order.
    fn note_object_loss(&mut self, kind: LossKind, id: u32, at: u64) {
        if let Some(&(_, first)) = self.losses.examples(kind).first() {
            if first <= at {
                return;
            }
            self.losses.forget(kind);
        }
        self.losses.note(kind, id, at);
    }

    fn note_object_losses(&mut self, event: &Event, at: u64) {
        let ElementState::Object(state) = &event.state else {
            return;
        };
        if !state.active || state.gain == Gain::MinusInfinity {
            return;
        }
        if state.size != [0.0; 3] {
            self.note_object_loss(LossKind::RenderObjectSize, event.id, at);
        }
        if (1..=5).contains(&state.zones) {
            self.note_object_loss(LossKind::RenderObjectZones, event.id, at);
        }
        if !state.elevation
            && state.pos[2] > 0.0
            && self
                .renderer
                .layout()
                .speakers
                .iter()
                .any(|s| s.position[2] > 0.0)
        {
            self.note_object_loss(LossKind::RenderObjectElevation, event.id, at);
        }
        if state.snap {
            self.note_object_loss(LossKind::RenderObjectSnap, event.id, at);
        }
        if state.screen_factor != 0.0 {
            self.note_object_loss(LossKind::ScreenReferenceDropped, event.id, at);
        }
    }

    /// The bypass flag only bypasses a non-unity trim. Read it beside the
    /// payload's trim configuration, which can change without an event.
    fn note_trim_bypasses(&mut self, oamd: &Oamd, element: &TrimElement, trims: &Trims, at: u64) {
        let Some(disable) = element.disable_per_object.as_ref() else {
            return;
        };
        if *trims == Trims::Off {
            return;
        }
        let Some(objects) = oamd.object_element() else {
            return;
        };
        let layout_trim = self.renderer.layout_trim();
        let ext = oamd
            .extended_object_element()
            .and_then(|x| x.ext_precision.as_ref());
        let first_object = oamd.program.bed_or_isf_objects();
        let step = BLOCK_OFFSET_STEP * self.motion_scale.max(1);
        for (index, (updates, &bypass)) in objects
            .objects
            .iter()
            .zip(disable)
            .enumerate()
            .take(self.renderer.elements())
        {
            if !bypass {
                continue;
            }
            for (block, (update, timing)) in updates.iter().zip(&objects.timing.blocks).enumerate()
            {
                if update.not_active || update.basic.gain == Gain::MinusInfinity {
                    continue;
                }
                let trim = if index < first_object {
                    self.renderer.bed_trim_db(index, trims)
                } else {
                    let steps = ext
                        .and_then(|v| v.get(index))
                        .and_then(|v| v.get(block))
                        .copied()
                        .unwrap_or_default();
                    let pos = damf_position(update.render.position(steps)).map(f64::from);
                    Some((
                        FIRST_OBJECT_ID + (index - first_object) as u32,
                        layout_trim.db(trims, pos),
                    ))
                };
                if let Some((id, db)) = trim
                    && db != 0.0
                {
                    let sample = at + u64::from(timing.block_offset_factor) * step;
                    self.note_object_loss(LossKind::TrimBypassDropped, id, sample);
                }
            }
        }
    }

    /// Queues an event, counted as one that reaches an element, as DAMF and
    /// ADM count the events they write. One of an element the output has no
    /// audio of (an id the programme does not have) is counted apart and
    /// left out, as it has nothing to place.
    pub(crate) fn push_event(
        &mut self,
        event: &Event,
        truehd: Option<TrueHdEventTime>,
    ) -> io::Result<()> {
        if !self.waiting.is_empty() {
            self.waiting.push_back(Told::Event(event.clone()));
            return Ok(());
        }
        let counted = truehd.is_none_or(|time| time.counted);
        let mut sample = event.sample_pos;
        let queued = if let Some(TrueHdEventTime {
            au_start,
            first_block,
            ..
        }) = truehd
        {
            if !counted && self.motion_scale == 0 {
                return Ok(());
            }
            if self.player_steps {
                self.renderer.use_player_steps();
            }
            let mut event = event.clone();
            event.sample_pos = truehd_sample(au_start, event.sample_pos);
            let ramp = match &mut event.state {
                ElementState::Bed(state) => &mut state.ramp,
                ElementState::Object(state) => &mut state.ramp,
            };
            *ramp = round_to_grid(u64::from(*ramp)) as u32;
            let extra = if !(au_start + 40 * self.motion_scale).is_multiple_of(GRID) {
                GRID * self.motion_scale
            } else {
                0
            };
            let restart_after = if first_block {
                if u64::from(*ramp) > extra { extra } else { 0 }
            } else {
                event.sample_pos += extra;
                0
            };
            sample = event.sample_pos;
            self.renderer
                .push_event_replacing_future(&event, restart_after, !counted)
        } else {
            self.renderer.push_event(event)
        };
        match queued {
            Err(RenderError::UnknownId(id)) => {
                if counted {
                    self.leave_out(id);
                }
                Ok(())
            }
            other => {
                other.map_err(io::Error::other)?;
                self.note_object_losses(event, sample.max(self.renderer.position()));
                self.events += u64::from(counted);
                Ok(())
            }
        }
    }

    /// Counts an event of an element the output has no audio of.
    fn leave_out(&mut self, id: u32) {
        self.left_out += 1;
        self.left_out_ids.insert(id);
    }

    /// Takes rows of 24-bit element samples; an element a row does not
    /// carry is silence. The rows are rendered a block at a time, the last
    /// block by [`Self::finish`]: an event comes before the rows of its
    /// sample, and takes effect at that sample however the rows are cut.
    pub(crate) fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        let n = self.renderer.elements();
        for row in rows {
            if !self.waiting.is_empty() && self.anew < Some(self.reached()) {
                self.tell_waiting()?;
            }
            let have = elements.min(row.len()).min(n);
            self.input
                .extend(row[..have].iter().map(|&v| v as f32 * SCALE));
            self.input.extend(std::iter::repeat_n(0.0, n - have));
            if self.input.len() >= BLOCK * n.max(1) {
                self.flush()?;
            }
        }
        Ok(())
    }

    /// Adds `channels` behind the elements ([`Renderer::add_channels`]), from
    /// the next frame on.
    pub(crate) fn add_channels(
        &mut self,
        channels: &[oadec_emdf::oamd::BedChannel],
    ) -> io::Result<()> {
        self.flush()?;
        self.renderer.add_channels(channels);
        Ok(())
    }

    /// The objects are those of another programme from sample `from` on
    /// ([`Renderer::begin_anew`]). Where the last beginning is not rendered yet
    /// this one waits for it: it would take its place, and the objects before
    /// that one would play on. What waits for a place at `from` or behind it
    /// holds nowhere: its trims are dropped, and its events only counted.
    pub(crate) fn begin_anew(&mut self, from: u64) {
        let mut waiting = std::mem::take(&mut self.waiting);
        let behind = |told: &Told| matches!(told, Told::Anew(at) if *at >= from);
        let holds = waiting.iter().position(behind).unwrap_or(waiting.len());
        for told in waiting.drain(holds..) {
            if let Told::Event(event) = told {
                // wherever its own sample is: the renderer does not hear of it,
                // and nothing of it is lost
                if self.ids.contains(&event.id) {
                    self.events += 1;
                } else {
                    self.leave_out(event.id);
                }
            }
        }
        self.waiting = waiting;
        let ahead = self.renderer.position()..from;
        if !self.waiting.is_empty() || self.anew.is_some_and(|at| ahead.contains(&at)) {
            self.waiting.push_back(Told::Anew(from));
        } else {
            self.anew = Some(from);
            self.renderer.begin_anew(from);
        }
    }

    /// The sample behind the rows there are.
    fn reached(&self) -> u64 {
        self.renderer.position() + (self.input.len() / self.renderer.elements().max(1)) as u64
    }

    /// Tells the renderer what waited for the last beginning, up to the next
    /// that has to.
    fn tell_waiting(&mut self) -> io::Result<()> {
        self.flush()?;
        for told in std::mem::take(&mut self.waiting) {
            match told {
                Told::Anew(from) => self.begin_anew(from),
                Told::Event(event) => self.push_event(&event, None)?,
                Told::Payload(oamd, at) => self.note_payload(&oamd, at.into()),
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        let n = self.renderer.elements();
        let frames = self.input.len().checked_div(n).unwrap_or(0);
        if frames == 0 {
            return Ok(());
        }
        let end = self.renderer.position() + frames as u64;
        while self.payloads.front().is_some_and(|(at, _)| *at < end) {
            let (at, oamd) = self.payloads.pop_front().expect("front exists");
            self.apply_payload(&oamd, at);
        }
        self.pending_distribution.retain(|&(at, distribution)| {
            if at >= end {
                return true;
            }
            if distribution.unsupported_layout {
                self.losses
                    .note(LossKind::RenderBedDistributionLayout, 0, at);
            }
            for _ in 0..distribution.unmeasured {
                self.losses
                    .note(LossKind::RenderBedDistributionUnmeasured, 0, at);
            }
            false
        });
        let outs = self.renderer.layout().channels();
        self.output.resize(frames * outs, 0.0);
        self.renderer.render(&self.input, &mut self.output);
        self.input.clear();
        match self.binaural.as_deref_mut() {
            Some((fold, _)) => {
                let mut ears = std::mem::take(&mut self.ears);
                ears.clear();
                fold.process(&self.output, &mut ears);
                let written = self.write(&ears, 2);
                self.ears = ears;
                written
            }
            None => {
                let output = std::mem::take(&mut self.output);
                let written = self.write(&output, outs);
                self.output = output;
                written
            }
        }
    }

    /// Writes interleaved frames of `channels`, counting what is above full
    /// scale. A sample that is not a finite number is not written: the
    /// render stops there with an error, rather than hand on a file of
    /// samples no player can take.
    fn write(&mut self, samples: &[f32], channels: usize) -> io::Result<()> {
        if let Some(i) = samples.iter().position(|v| !v.is_finite()) {
            return Err(io::Error::other(format!(
                "render: sample {} of channel {} of the output is not a finite number; the render stops at frame {}",
                samples[i],
                i % channels,
                self.frames + (i / channels) as u64
            )));
        }
        self.bytes.clear();
        for &v in samples {
            if v.abs() > 1.0 {
                self.over += 1;
            }
            self.peak = self.peak.max(v.abs());
            self.bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.frames += (samples.len() / channels) as u64;
        self.out.write(&self.bytes)
    }

    /// The input of the render: its files are partial where it ends inside a
    /// unit.
    pub(crate) fn of_input(&mut self, input: &crate::output::OutputGuard) {
        self.out.of_input(input);
    }

    /// Takes the dialogue level of the presentation as the stream codes it, a
    /// number of dB under full scale; 0 is reserved and read as 31.
    pub(crate) fn dialogue_level(&mut self, code: u8) {
        self.dialogue_level = (1..31).contains(&code).then_some(-i32::from(code));
    }

    /// The render ends before the stream does, and `why`: it is partial.
    pub(crate) fn ends_early(&mut self, why: crate::output::Cut) {
        self.out.ends_early(why);
    }

    /// The decode could not go on: what was rendered is kept as partial
    /// ([`PcmFile::given_up`]).
    pub(crate) fn given_up(mut self) -> Vec<String> {
        self.ends_early(crate::output::Cut::Decode);
        let said = self.close().ok().and_then(|_| self.out.partial_said());
        said.into_iter().chain(self.out.given_up()).collect()
    }

    /// Closes the file and says what was rendered. A close that fails
    /// takes the files back, and the error carries what could not be
    /// removed ([`crate::output::NotTakenBack`]), as it does where a write
    /// failed before and took them back then.
    pub(crate) fn finish(mut self) -> anyhow::Result<Rendered> {
        self.close().map_err(|e| {
            self.out.nothing();
            crate::output::carrying(e.into(), self.out.given_up())
        })
    }

    pub(crate) fn discard(mut self) -> Vec<String> {
        self.out.nothing();
        self.out.given_up()
    }

    fn close(&mut self) -> io::Result<Rendered> {
        self.flush()?;
        // Still account for metadata whose effective sample was beyond EOF.
        while !self.waiting.is_empty() {
            self.anew = None;
            self.tell_waiting()?;
        }
        while let Some((at, oamd)) = self.payloads.pop_front() {
            self.apply_payload(&oamd, at);
        }
        let mut said = Vec::new();
        let mut directions = Vec::new();
        let ears = self.binaural.is_some();
        if let Some(taken) = self.binaural.take() {
            let (mut fold, headphones) = *taken;
            let mut ears = std::mem::take(&mut self.ears);
            ears.clear();
            fold.finish(&mut ears);
            self.write(&ears, 2)?;
            said = binaural_said(&fold, &headphones, self.peak);
            directions = fold.choices().to_vec();
        }
        self.out.finish()?;
        let rf64 = self.out.rf64();
        said.extend(self.out.files_said());
        said.extend(self.out.partial_said());
        self.path = match self.out.delivered() {
            [file] if !self.out.form().split => file.path.clone(),
            [file, ..] if file.partial.is_some() => {
                // `film.*.wav`, or `film.*` of a name without an extension
                let at_the_end = self.path.extension().is_some_and(|e| e == "*");
                oadec_spatial::staged::partial_name(&self.path, at_the_end)
            }
            _ => std::mem::take(&mut self.path),
        };
        let layout = self.renderer.layout();
        if let Some(mode) = self.mode {
            said.push(warp_said(layout, mode));
        }
        if let Some(line) = self.mask_note.take() {
            said.push(line);
        }
        if self.trims_unapplied > 0 {
            let what: Vec<&str> = self.unapplied.iter().copied().collect();
            said.push(format!(
                "render: {} of {} changes of the programme's trims carry {}, which a render to {} \
                 does not apply (docs/render.md)",
                self.trims_unapplied,
                self.trim_changes,
                what.join(" and "),
                layout.name
            ));
        }
        let mut losses = std::mem::take(&mut self.losses);
        let beyond_end: Vec<_> = losses
            .iter()
            .map(|(kind, _)| kind)
            .filter(|&kind| {
                kind.render_object_field().is_some() && losses.examples(kind)[0].1 >= self.frames
            })
            .collect();
        for kind in beyond_end {
            losses.forget(kind);
        }
        if self.isf_objects > 0 {
            said.push(format!(
                "render: {} intermediate-spatial-format objects are not rendered: the matrices ETSI publishes for AC-4 are not applied (docs/oamd.md)",
                self.isf_objects
            ));
        }
        if self.renderer.late_events() > 0 {
            said.push(format!(
                "render: {} events came after the samples they apply to and took effect at the next one",
                self.renderer.late_events()
            ));
        }
        let over = Clipping {
            samples: self.over,
            peak: self.peak,
            // the gain that 24-bit integers of the same render would need
            bits: 24,
        };
        let level = if self.integers {
            // an integer render never clips without saying so (round 10, K45)
            let clipping = self.out.clipping();
            said.extend(clipping.and_then(|c| c.said()));
            clipping.map(Level::Clipped)
        } else {
            if let Some((peak, gain)) = over.peak_dbfs().zip(over.gain_db()) {
                said.push(format!(
                    "render: {} samples above full scale, kept in the float output (peak \
                     {peak:+.2} dBFS); a gain of {gain:.2} dB or lower would bring them under it",
                    self.over
                ));
            }
            Some(Level::AboveFullScale(over))
        };
        if let Some(db) = self.dialogue_level {
            said.push(format!(
                "render: the presentation states a dialogue level of {db} dB; the gain of {} dB \
                 that a player levels it to -31 dB with is not applied",
                -31 - db
            ));
        }
        if self.left_out > 0 {
            let ids: Vec<String> = self.left_out_ids.iter().map(u32::to_string).collect();
            said.push(format!(
                "render: {} events of elements the programme of the audio does not have (id {}) \
                 were left out: no column of the audio is theirs",
                self.left_out,
                ids.join(", ")
            ));
        }
        Ok(Rendered {
            frames: self.frames,
            channels: if ears { 2 } else { layout.channels() },
            events: self.events,
            rf64,
            files: self.out.form().split.then(|| self.out.paths().len()),
            paths: self.out.paths().to_vec(),
            path: self.path.clone(),
            losses,
            said,
            directions,
            level,
            dialogue_level: self.dialogue_level,
        })
    }
}

/// A number of degrees, as short as it is exact to a hundredth.
fn degrees(x: f64) -> String {
    degrees_to(x, 2)
}

/// A number of degrees to so many places, without the zeros at its end.
fn degrees_to(x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// An angle above [`FAR_DIRECTION`], to a hundredth, or to as many places
/// as it takes to read as one above it.
fn far_degrees(x: f64) -> String {
    (2..9)
        .map(|places| degrees_to(x, places))
        .find(|s| s.parse::<f64>().is_ok_and(|said| said > FAR_DIRECTION))
        .unwrap_or_else(|| degrees_to(x, 9))
}

/// The one line that warns of the loudspeakers further than
/// [`FAR_DIRECTION`] from the measured direction they take, if any is.
fn far_said(choices: &[Choice]) -> Option<String> {
    let far: Vec<String> = choices
        .iter()
        .filter(|c| is_far(c))
        .map(|c| format!("{} ({} off)", c.speaker, far_degrees(c.error)))
        .collect();
    (!far.is_empty()).then(|| {
        format!(
            "warning: the HRIR set measures no direction within {FAR_DIRECTION} degrees of {}; \
             each is heard from the nearest one it has",
            far.join(", ")
        )
    })
}

/// What a binaural render says: what it folded through, the measured
/// direction each virtual loudspeaker took and how far it is from the
/// loudspeaker's own, the LFE, and the peak of the two ears.
fn binaural_said(fold: &Binaural, headphones: &Headphones, peak: f32) -> Vec<String> {
    let hrir = &headphones.hrir;
    let mut said = vec![format!(
        "render: binaural, a virtual {VIRTUAL_LAYOUT} through {} ({} directions of {} taps at {} Hz, made from {}; licence: {})",
        hrir.name,
        hrir.set.directions().len(),
        hrir.set.taps(),
        hrir.set.rate(),
        hrir.source,
        hrir.license.lines().next().unwrap_or("none given"),
    )];
    let choices = fold.choices();
    let each: Vec<String> = choices
        .iter()
        .map(|c| {
            format!(
                "{} {}/{} from {}/{} ({} off)",
                c.speaker,
                degrees(c.azimuth),
                degrees(c.elevation),
                degrees(c.measured.azimuth),
                degrees(c.measured.elevation),
                degrees(c.error)
            )
        })
        .collect();
    let worst = choices.iter().map(|c| c.error).fold(0.0, f64::max);
    said.push(format!(
        "render: the nearest measured direction of each loudspeaker (azimuth/elevation, degrees): {}; at most {} degrees off",
        each.join(", "),
        degrees(worst)
    ));
    said.extend(far_said(choices));
    said.push(match fold.lfe_db() {
        Some(db) => format!("render: the LFE in both ears at {db:+} dB, through no HRIR"),
        None => "render: the LFE left out".to_string(),
    });
    said.push(if peak > 0.0 {
        format!(
            "render: peak {:.2} dBFS ({peak}), not limited",
            20.0 * f64::from(peak).log10()
        )
    } else {
        "render: peak: silence".to_string()
    });
    said
}

/// What a finished render says.
pub(crate) struct Rendered {
    pub(crate) frames: u64,
    pub(crate) channels: usize,
    pub(crate) events: u64,
    pub(crate) rf64: bool,
    /// The files of a split output.
    pub(crate) files: Option<usize>,
    /// Where the files are.
    pub(crate) paths: Vec<PathBuf>,
    /// The name the summary gives the output: its file, or the pattern of
    /// its mono files (`name.*.wav`), which is no file.
    pub(crate) path: PathBuf,
    pub(crate) losses: LossLedger,
    pub(crate) said: Vec<String>,
    /// The measured direction each virtual loudspeaker of a binaural render
    /// took; empty for loudspeakers.
    pub(crate) directions: Vec<Choice>,
    pub(crate) level: Option<Level>,
    /// See [`RenderWriter::dialogue_level`].
    pub(crate) dialogue_level: Option<i32>,
}

/// How far a render went over full scale.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Level {
    /// Of integers, which end there.
    Clipped(Clipping),
    /// Of floats, which are kept.
    AboveFullScale(Clipping),
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::output::Container;
    use oadec_emdf::oamd::BedChannel;
    use oadec_emdf::oamd::Gain;
    use oadec_render::Renderer;
    use oadec_spatial::program::{
        BedState, ElementState, FIRST_OBJECT_ID, ObjectState, bed_channel_id,
    };

    fn object_event(sample_pos: u64, pos: [f32; 3], ramp: u32) -> Event {
        Event {
            id: FIRST_OBJECT_ID,
            sample_pos,
            state: ElementState::Object(ObjectState {
                active: true,
                pos,
                snap: false,
                elevation: true,
                zones: 0,
                size: [0.0; 3],
                importance: 1.0,
                gain: Gain::Db(0),
                ramp,
                trim_bypass: false,
                screen_factor: 0.0,
                depth_factor: 0.25,
            }),
            previous: None,
        }
    }

    fn truehd_first(au_start: u64) -> Option<TrueHdEventTime> {
        Some(TrueHdEventTime {
            au_start,
            first_block: true,
            counted: true,
        })
    }

    /// The position steps of `player` are for a TrueHD render with the
    /// player's timing, at 48 kHz and to a layout they were measured in: each
    /// condition alone leaves the samples as they are without that timing.
    #[test]
    fn the_player_steps_need_truehd_player_timing_at_48_khz_and_a_measured_layout() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let form = PcmForm::of(Container::Pcm);
        let speakers = |name| RenderTo::speakers(layout_named(name).unwrap(), form);
        let headphones = RenderTo::binaural(synthetic_hrir(48_000), None, form);
        // no ramp and the first sample: the timing itself changes nothing
        let event = object_event(0, damf_position([40.0 / 62.0, 13.0 / 62.0, 4.0 / 15.0]), 0);
        for (name, to, rate, changes) in [
            ("steps", speakers("5.1.4"), 48_000, true),
            ("rate-44", speakers("5.1.4"), 44_100, false),
            ("rate-96", speakers("5.1.4"), 96_000, false),
            ("steps-7", speakers("7.1.2"), 48_000, true),
            ("steps-5", speakers("5.1.2"), 48_000, true),
            ("layout", speakers("7.1.4"), 48_000, false),
            ("binaural", headphones.clone(), 48_000, false),
            (
                "binaural-5",
                RenderTo {
                    layout: layout_named("5.1.4").unwrap(),
                    ..headphones
                },
                48_000,
                false,
            ),
        ] {
            let render = |truehd| {
                let path = std::env::temp_dir().join(format!(
                    "oadec-player-steps-{name}-{}.pcm",
                    std::process::id()
                ));
                let mut writer = RenderWriter::create(&path, &program, rate, &to, None).unwrap();
                writer.push_event(&event, truehd).unwrap();
                writer
                    .write_frames(std::iter::repeat_n(&[4_194_304][..], 64), 1)
                    .unwrap();
                writer.finish().unwrap();
                let pcm = std::fs::read(&path).unwrap();
                std::fs::remove_file(path).unwrap();
                pcm
            };
            assert_eq!(render(truehd_first(0)) != render(None), changes, "{name}");
        }
    }

    /// A payload with nothing but the warp mode `mode` and automatic trims.
    fn warp_payload(mode: WarpMode) -> Oamd {
        use oadec_emdf::oamd::Element;
        let mut oamd = Oamd::parse(&crate::oamd::vectors::trim_surround(6)).unwrap();
        oamd.elements
            .retain(|md| matches!(md.element, Element::Trim(_)));
        let Element::Trim(trim) = &mut oamd.elements[0].element else {
            unreachable!()
        };
        (trim.warp_mode, trim.global_trim_mode) = (mode.code(), 0);
        oamd
    }

    /// 7.1.2 pans alike in every warp mode, and the steps of `player` in it
    /// are of a stream that names warping or none: the mode of each payload
    /// counts from its first sample on, and a held object moves over its ramp.
    /// 5.1.4 keeps the mode it was opened with.
    #[test]
    fn the_player_steps_follow_the_warp_mode_the_stream_names() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let form = PcmForm::of(Container::Pcm);
        let pos = damf_position([40.0 / 62.0, 13.0 / 62.0, 4.0 / 15.0]);
        let render = |layout: &str, steps: bool, warp, modes: &[(u64, WarpMode)]| {
            let path = std::env::temp_dir().join(format!(
                "oadec-player-warp-{layout}-{}.pcm",
                std::process::id()
            ));
            let to = RenderTo::speakers(layout_named(layout).unwrap(), form);
            let mut writer = RenderWriter::create(&path, &program, 48_000, &to, warp).unwrap();
            writer.player_steps &= steps;
            // repeated, as a stream does: the gains are kept ones
            for ramp in [0, 64] {
                writer
                    .push_event(&object_event(0, pos, ramp), truehd_first(0))
                    .unwrap();
            }
            for &(sample, mode) in modes {
                writer.note_payload(
                    &warp_payload(mode),
                    PayloadTime {
                        sample,
                        au_start: Some(sample),
                    },
                );
            }
            writer
                .write_frames(std::iter::repeat_n(&[4_194_304][..], 2048), 1)
                .unwrap();
            writer.finish().unwrap();
            let pcm = std::fs::read(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            pcm.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect::<Vec<_>>()
        };
        let (normal, warping) = (WarpMode::Normal, WarpMode::Warping);
        let old = render("7.1.2", false, None, &[]);
        let steps = render("7.1.2", true, None, &[]);
        assert_ne!(old, steps);
        for mode in [normal, WarpMode::ProLogicIIx, WarpMode::LoRo] {
            assert!(render("7.1.2", true, None, &[(0, mode)]) == old, "{mode:?}");
        }
        assert!(render("7.1.2", true, None, &[(0, warping), (640, warping)]) == steps);

        for (modes, first, last) in [
            ([(0, warping), (640, normal)], &steps, &old),
            ([(0, normal), (640, warping)], &old, &steps),
        ] {
            let out = render("7.1.2", true, None, &modes);
            // where the change falls on the player's grid, a block or two on
            let begin = out.iter().zip(first).position(|(a, b)| a != b).unwrap() / 10;
            assert!((640..=704).contains(&begin), "{begin}");
            assert!(out[(begin + 64) * 10..] == last[(begin + 64) * 10..]);
            // from the change on no sample moves by more than the ramp has it
            let whole = (0..10)
                .map(|c| (first[c + 10_240] - last[c + 10_240]).abs())
                .fold(0.0, f32::max);
            assert!(whole > 1e-6);
            for i in 6400..out.len() {
                let moved = (out[i] - out[i - 10]).abs();
                assert!(moved <= whole / 64.0 + 1e-7, "{i}: {moved} of {whole}");
            }
        }

        let opened = render("5.1.4", true, Some(warping), &[]);
        assert!(render("5.1.4", true, Some(warping), &[(0, normal)]) == opened);
        assert!(opened != render("5.1.4", false, Some(warping), &[]));
    }

    #[test]
    fn truehd_object_notices_require_a_rendered_position_and_audible_state() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        for (name, layout, z, active, gain, sample, expected) in [
            ("flags", "7.1.4", 0.5, true, Gain::Db(0), 0, 5),
            ("floor", "7.1.4", 0.0, true, Gain::Db(0), 0, 4),
            ("below", "7.1.4", -0.5, true, Gain::Db(0), 0, 3),
            ("flat", "7.1", 0.5, true, Gain::Db(0), 0, 4),
            ("outside", "7.1.4", 0.5, true, Gain::Db(0), 128, 0),
            ("inactive", "7.1.4", 0.5, false, Gain::Db(0), 0, 0),
            ("muted", "7.1.4", 0.5, true, Gain::MinusInfinity, 0, 0),
        ] {
            let to = RenderTo::speakers(layout_named(layout).unwrap(), PcmForm::of(Container::Pcm));
            let path = std::env::temp_dir().join(format!(
                "oadec-render-notices-{name}-{}.pcm",
                std::process::id()
            ));
            let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            let mut event = object_event(sample, [0.0, -0.5, z], 0);
            let ElementState::Object(state) = &mut event.state else {
                unreachable!()
            };
            state.active = active;
            state.gain = gain;
            state.size = [0.0, 0.5, 0.0];
            state.zones = if name == "below" { 6 } else { 1 };
            state.elevation = false;
            state.snap = true;
            state.screen_factor = 0.125;
            writer.push_event(&event, truehd_first(sample)).unwrap();
            writer
                .write_frames(std::iter::repeat_n(&[1_000][..], 64), 1)
                .unwrap();
            let finished = writer.finish().unwrap();
            std::fs::remove_file(path).unwrap();
            let count = finished
                .losses
                .lines("render")
                .iter()
                .filter(|line| line.contains("is not applied"))
                .count();
            assert_eq!(count, expected, "{name}: {:?}", finished.said);
        }
    }

    #[test]
    fn object_notices_follow_the_earliest_effective_sample() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let to = RenderTo::speakers(layout_named("7.1.4").unwrap(), PcmForm::of(Container::Pcm));
        for (name, frames, events, expected) in [
            ("earlier-target", 40, &[128, 0][..], 1),
            ("truehd-grid", 40, &[48][..], 1),
            ("late-at-end", BLOCK, &[0][..], 0),
        ] {
            let path = std::env::temp_dir().join(format!(
                "oadec-object-notice-time-{name}-{}.pcm",
                std::process::id()
            ));
            let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            let rows = || std::iter::repeat_n(&[1_000][..], frames);
            if frames == BLOCK {
                writer.write_frames(rows(), 1).unwrap();
            }
            for &at in events {
                let mut event = object_event(at, [0.0; 3], 0);
                let ElementState::Object(state) = &mut event.state else {
                    unreachable!()
                };
                state.snap = true;
                writer.push_event(&event, truehd_first(0)).unwrap();
            }
            if frames < BLOCK {
                writer.write_frames(rows(), 1).unwrap();
            }
            let finished = writer.finish().unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(
                finished.losses.count(LossKind::RenderObjectSnap),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn truehd_trim_bypass_reports_only_an_effective_request() {
        use oadec_emdf::oamd::{Element, ExtendedObjectElement};

        let original = Oamd::parse(&crate::oamd::vectors::trim_surround(6)).unwrap();
        let to = RenderTo::speakers(layout_named("5.1.4").unwrap(), PcmForm::of(Container::Pcm));
        let program = Program::from_oamd(&original);
        let warning = "render: per-element trim bypass is not applied (docs/render.md)";
        for (name, mode, bypass, y, sample, expected) in [
            ("flags", 0, Some(&[true][..]), 50, 0, true),
            ("absent", 0, None, 50, 0, false),
            ("global-off", 1, Some(&[true][..]), 50, 0, false),
            ("unity", 0, Some(&[true][..]), 0, 0, false),
            ("outside", 0, Some(&[true][..]), 50, 128, false),
            ("no-column", 0, Some(&[false, true][..]), 50, 0, false),
            ("late-block", 0, Some(&[true][..]), 50, 0, false),
            ("muted", 0, Some(&[true][..]), 50, 0, false),
            ("inactive", 0, Some(&[true][..]), 50, 0, false),
            ("extended-position", 0, Some(&[true][..]), 0, 0, true),
        ] {
            let mut payload = original.clone();
            let count = bypass.map_or(1, <[bool]>::len);
            payload.object_count = count;
            payload.program.dynamic_objects = count;
            for element in &mut payload.elements {
                match &mut element.element {
                    Element::Object(objects) => {
                        let update = &mut objects.objects[0][0];
                        update.render.position_code[1] = y;
                        update.basic.gain = if name == "muted" {
                            Gain::MinusInfinity
                        } else {
                            Gain::Db(0)
                        };
                        update.not_active = name == "inactive";
                        if name == "late-block" {
                            objects.timing.blocks[0].block_offset_factor = 2;
                        }
                        objects.objects.resize(count, objects.objects[0].clone());
                    }
                    Element::Trim(trim) => {
                        trim.global_trim_mode = mode;
                        trim.disable_per_object = bypass.map(<[bool]>::to_vec);
                    }
                    _ => {}
                }
            }
            if name == "extended-position" {
                let mut element = payload.elements[0].clone();
                element.element = Element::ExtendedObject(ExtendedObjectElement {
                    ext_precision: Some(vec![vec![[0, 1, 0]]]),
                    ..ExtendedObjectElement::default()
                });
                payload.elements.push(element);
            }
            let path = std::env::temp_dir().join(format!(
                "oadec-render-bypass-{name}-{}.pcm",
                std::process::id()
            ));
            let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            writer.note_payload(
                &payload,
                PayloadTime {
                    sample,
                    au_start: Some(sample),
                },
            );
            writer
                .write_frames(std::iter::repeat_n(&[1_000][..], 64), 1)
                .unwrap();
            let rendered = writer.finish().unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(
                rendered
                    .losses
                    .lines("render")
                    .iter()
                    .any(|line| line == warning),
                expected,
                "{name}: {:?}",
                rendered.said
            );
        }
    }

    #[test]
    fn truehd_updates_use_the_au_grid_and_supersede_future_targets() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let path =
            std::env::temp_dir().join(format!("oadec-render-grid-{}.pcm", std::process::id()));
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let mut w = RenderWriter::create(&path, &program, 96_000, &to, None).unwrap();
        let row = [4_194_304];
        let left = [-1.0, 1.0, 0.0];
        let right = [1.0, 1.0, 0.0];
        assert_eq!([15, 16, 17].map(round_to_grid), [0, 0, 32]);
        w.push_event(&object_event(0, left, 0), truehd_first(0))
            .unwrap();
        w.push_event(&object_event(113, left, 0), truehd_first(0))
            .unwrap();
        w.write_frames(std::iter::repeat_n(&row[..], 80), 1)
            .unwrap();
        // P2 has put the local offset and ramp on the 96 kHz clock already.
        // 80 + (7 & !1) + 2*5 rounds to 64; 2*9 rounds to 32.
        w.push_event(&object_event(96, right, 0), truehd_first(80))
            .unwrap();
        w.push_event(&object_event(96, right, 18), truehd_first(80))
            .unwrap();
        w.write_frames(std::iter::repeat_n(&row[..], BLOCK + 5 - 80), 1)
            .unwrap();
        w.push_event(
            &object_event(BLOCK as u64 + 5, left, 16),
            truehd_first(BLOCK as u64 + 5),
        )
        .unwrap();
        w.write_frames(std::iter::repeat_n(&row[..], 2), 1).unwrap();
        assert_eq!(w.renderer.late_events(), 0);
        assert_eq!(w.finish().unwrap().frames, BLOCK as u64 + 7);
        let output = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let samples = |at: usize| {
            [0, 4]
                .map(|c| f32::from_le_bytes(output[at * 8 + c..at * 8 + c + 4].try_into().unwrap()))
        };
        assert_eq!(samples(64), [0.5, 0.0]);
        assert_eq!(samples(80), [0.25, 0.25]);
        assert_eq!(samples(95), [0.015625, 0.484375]);
        assert_eq!(samples(96), [0.0, 0.5]);
        assert_eq!(samples(128), [0.0, 0.5]);
        assert_eq!(samples(BLOCK - 1), [0.0, 0.5]);
        assert_eq!(samples(BLOCK), [0.5, 0.0]);
    }

    #[test]
    fn truehd_ramp_restarts_and_later_blocks_shift_on_the_au_clock() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let left = [-1.0, 1.0, 0.0];
        let right = [1.0, 1.0, 0.0];
        let row = [4_194_304];
        for (rate, au, start, extra) in [(48_000, 40, 32, 32), (96_000, 160, 160, 64)] {
            for supersede in [false, true] {
                let path = std::env::temp_dir().join(format!(
                    "oadec-render-restart-{}-{rate}-{supersede}.pcm",
                    std::process::id(),
                ));
                let mut w = RenderWriter::create(&path, &program, rate, &to, None).unwrap();
                // These rows can also be concealment before the first OAMD.
                w.write_frames(std::iter::repeat_n(&row[..], au), 1)
                    .unwrap();
                w.push_event(
                    &object_event(au as u64, left, 2 * extra),
                    truehd_first(au as u64),
                )
                .unwrap();
                w.push_event(
                    &object_event(au as u64 + 2 * u64::from(extra), left, 0),
                    Some(TrueHdEventTime {
                        au_start: au as u64,
                        first_block: false,
                        counted: true,
                    }),
                )
                .unwrap();
                if supersede {
                    let next_au = start + u64::from(extra);
                    w.push_event(&object_event(next_au, right, 0), truehd_first(next_au))
                        .unwrap();
                }
                w.write_frames(std::iter::repeat_n(&row[..], 400), 1)
                    .unwrap();
                assert_eq!(w.finish().unwrap().events, if supersede { 3 } else { 2 });
                let output = std::fs::read(&path).unwrap();
                std::fs::remove_file(path).unwrap();
                let left_at = |at: u64| {
                    let i = at as usize * 8;
                    f32::from_le_bytes(output[i..i + 4].try_into().unwrap())
                };
                let mid = u64::from(extra);
                assert_eq!(left_at(start), 0.0);
                assert_eq!(left_at(start + mid / 2), 0.125);
                if supersede {
                    assert_eq!(left_at(start + mid), 0.0);
                    assert_eq!(left_at(start + 3 * mid), 0.0);
                } else {
                    assert_eq!(left_at(start + mid), 0.25);
                    assert_eq!(left_at(start + 2 * mid), 0.375);
                    assert!(left_at(start + 3 * mid - 1) < 0.5);
                    assert_eq!(left_at(start + 3 * mid), 0.5);
                }
            }
        }
        assert_eq!(
            [44_100, 88_200, 176_400, 192_000].map(motion_scale),
            [1, 2, 0, 0]
        );
    }

    fn player_bed_with_payloads(
        tag: &str,
        payloads: &[(&Oamd, u64, u64)],
        frames: usize,
    ) -> Vec<[f32; 12]> {
        let layout = oadec_render::layout("7.1.4").unwrap();
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let path =
            std::env::temp_dir().join(format!("oadec-player-bed-{tag}-{}.pcm", std::process::id()));
        let program = Program {
            beds: vec![BedChannel::from_standard(15)],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        writer
            .push_event(
                &Event {
                    id: bed_channel_id(BedChannel::Ls),
                    sample_pos: 0,
                    state: ElementState::Bed(BedState {
                        active: true,
                        importance: 1.0,
                        gain: Gain::Db(0),
                        ramp: 0,
                        trim_bypass: false,
                    }),
                    previous: None,
                },
                truehd_first(0),
            )
            .unwrap();
        let row = [0, 0, 0, 0, 4_194_304, 0];
        let mut written = 0;
        for &(oamd, au, offset) in payloads {
            let au_frame = au as usize;
            writer
                .write_frames(std::iter::repeat_n(&row[..], au_frame - written), 6)
                .unwrap();
            written = au_frame;
            writer.note_payload(
                oamd,
                PayloadTime {
                    sample: au + offset,
                    au_start: Some(au),
                },
            );
        }
        writer
            .write_frames(std::iter::repeat_n(&row[..], frames - written), 6)
            .unwrap();
        writer.finish().unwrap();
        let pcm = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        pcm.as_chunks::<48>()
            .0
            .iter()
            .map(|frame| {
                std::array::from_fn(|ch| {
                    f32::from_le_bytes(frame[4 * ch..4 * ch + 4].try_into().unwrap())
                })
            })
            .collect()
    }

    fn player_bed_payload(surround_db: Option<f32>, distribute: bool) -> Oamd {
        use oadec_emdf::oamd::{Bed, Element, TrimConfig};
        let mut oamd = Oamd::parse(&crate::oamd::vectors::trim_surround(6)).unwrap();
        oamd.elements
            .retain(|md| matches!(md.element, Element::Trim(_)) && surround_db.is_some());
        if let Some(md) = oamd.elements.first_mut()
            && let Element::Trim(trim) = &mut md.element
        {
            trim.configs = vec![
                TrimConfig {
                    surround_db,
                    ..TrimConfig::default()
                };
                9
            ];
        }
        oamd.program.beds = vec![Bed {
            lfe_only: false,
            standard: true,
            channels: BedChannel::from_standard(15),
        }];
        oamd.program.bed_chan_distribute = distribute;
        oamd
    }

    #[test]
    fn render_records_only_the_beds_left_on_ordinary_routing() {
        use oadec_emdf::oamd::Bed;
        let applied = player_bed_payload(None, true);
        let mut mixed = applied.clone();
        mixed.program.beds.push(Bed {
            lfe_only: false,
            standard: true,
            channels: BedChannel::from_standard(16),
        });
        let mut unrequested = mixed.clone();
        unrequested.program.bed_chan_distribute = false;
        let mut lfe_only = applied.clone();
        lfe_only.program.beds = vec![Bed {
            lfe_only: true,
            standard: true,
            channels: vec![BedChannel::LFE],
        }];
        for (name, metadata, layout, expected) in [
            ("applied", &applied, "7.1.4", [0, 0]),
            ("mixed", &mixed, "7.1.4", [0, 1]),
            ("measured-no-effect", &mixed, "5.1.4", [0, 0]),
            ("unrequested", &unrequested, "5.1.4", [0, 0]),
            ("lfe-only", &lfe_only, "5.1.4", [0, 0]),
        ] {
            let to = RenderTo::speakers(layout_named(layout).unwrap(), PcmForm::of(Container::Pcm));
            let program = Program::from_oamd(metadata);
            let path = std::env::temp_dir().join(format!(
                "oadec-render-bed-notices-{name}-{}.pcm",
                std::process::id()
            ));
            let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            writer.note_payload(metadata, 0_u64.into());
            writer.note_payload(metadata, 64_u64.into());
            let row = vec![0; program.elements()];
            writer
                .write_frames(std::iter::repeat_n(row.as_slice(), 64), row.len())
                .unwrap();
            let result = writer.finish().unwrap();
            std::fs::remove_file(path).unwrap();
            let counts = [
                LossKind::RenderBedDistributionLayout,
                LossKind::RenderBedDistributionUnmeasured,
            ]
            .map(|kind| result.losses.count(kind));
            assert_eq!(counts, expected, "{name}");
            assert!(!result.losses.declared_loss());
        }
    }

    #[test]
    fn render_counts_only_distribution_requests_inside_the_pcm() {
        let mut on = player_bed_payload(None, true);
        on.program.beds[0].channels = BedChannel::from_standard(16);
        let mut off = on.clone();
        off.program.bed_chan_distribute = false;
        let program = Program::from_oamd(&on);
        let to = RenderTo::speakers(layout_named("7.1.4").unwrap(), PcmForm::of(Container::Pcm));
        for player in [false, true] {
            for early in [false, true] {
                let path = std::env::temp_dir().join(format!(
                    "oadec-distribution-end-{player}-{early}-{}.pcm",
                    std::process::id()
                ));
                let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
                let time = |sample| PayloadTime {
                    sample,
                    au_start: player.then_some(0),
                };
                if early {
                    writer.note_payload(&on, time(0));
                    writer.note_payload(&off, time(32));
                }
                writer.note_payload(&on, time(64));
                let row = vec![0; program.elements()];
                writer
                    .write_frames(std::iter::repeat_n(row.as_slice(), 64), row.len())
                    .unwrap();
                let result = writer.finish().unwrap();
                std::fs::remove_file(path).unwrap();
                assert_eq!(
                    result
                        .losses
                        .count(LossKind::RenderBedDistributionUnmeasured),
                    u64::from(early)
                );
            }
        }
    }
    #[test]
    fn player_payloads_keep_the_last_arriving_bed_settings() {
        let latest = player_bed_payload(Some(0.0), false);
        let control = player_bed_with_payloads("control", &[(&latest, 200, 0)], 480);
        for (tag, earlier) in [
            ("trim", player_bed_payload(Some(-6.0), false)),
            ("distribution", player_bed_payload(None, true)),
        ] {
            let earlier_alone = player_bed_with_payloads(tag, &[(&earlier, 160, 100)], 480);
            assert_ne!(earlier_alone[400], control[400], "{tag} changes the bed");
            for offset in [24, 100] {
                let rendered = player_bed_with_payloads(
                    tag,
                    &[(&earlier, 160, offset), (&latest, 200, 0)],
                    480,
                );
                assert_eq!(rendered[400], control[400], "{tag}, offset {offset}");
            }
        }

        // A payload without trims leaves the most recently supplied trims in force.
        let trim = player_bed_payload(Some(-6.0), false);
        let flag_only = player_bed_payload(None, true);
        let both = player_bed_payload(Some(-6.0), true);
        let combined =
            player_bed_with_payloads("separate", &[(&trim, 160, 100), (&flag_only, 200, 0)], 480);
        let expected = player_bed_with_payloads("combined", &[(&both, 200, 0)], 480);
        assert_eq!(combined[400], expected[400]);
    }

    #[test]
    fn player_payload_before_the_pcm_block_end_applies_in_that_block() {
        let trim = player_bed_payload(Some(-6.0), false);
        let within = player_bed_with_payloads("within", &[(&trim, 80, 0)], 128);
        let seam = player_bed_with_payloads("seam", &[(&trim, 4080, 0)], BLOCK + 32);
        assert_ne!(within[63], within[64]);
        assert_eq!(&seam[BLOCK - 33..], &within[63..]);
    }

    #[test]
    fn player_restart_uses_the_96_khz_au_length() {
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let path =
            std::env::temp_dir().join(format!("oadec-player-96-au-{}.pcm", std::process::id()));
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let mut writer = RenderWriter::create(&path, &program, 96_000, &to, None).unwrap();
        let row = [4_194_304];
        writer
            .write_frames(std::iter::repeat_n(&row[..], 80), 1)
            .unwrap();
        writer
            .push_event(&object_event(80, [-1.0, 1.0, 0.0], 128), truehd_first(80))
            .unwrap();
        writer
            .write_frames(std::iter::repeat_n(&row[..], 160), 1)
            .unwrap();
        writer.finish().unwrap();
        let pcm = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        // The AU ends at 160, on the grid. At frame 160 the original ramp
        // from frame 64 is three quarters through, with no restart.
        let i = 160 * 8;
        assert_eq!(f32::from_le_bytes(pcm[i..i + 4].try_into().unwrap()), 0.375);
    }

    /// ETSI publishes matrices that render intermediate spatial format for
    /// AC-4; the notice says why they are not applied, and not that there
    /// are none.
    #[test]
    fn r19_the_notice_of_silent_isf_objects_gives_the_reason_that_holds() {
        let path =
            std::env::temp_dir().join(format!("oadec-render-isf-{}.pcm", std::process::id()));
        let program = Program {
            beds: Vec::new(),
            isf_index: Some(0),
            isf_objects: 4,
            dynamic_objects: 0,
        };
        let layout = oadec_render::layout("7.1.4").unwrap();
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        writer
            .write_frames([&[1 << 20; 4][..]].into_iter(), 4)
            .unwrap();
        let said = writer.finish().unwrap().said;
        let pcm = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(pcm.iter().all(|&b| b == 0));
        let line = "render: 4 intermediate-spatial-format objects are not rendered: \
                    the matrices ETSI publishes for AC-4 are not applied (docs/oamd.md)";
        assert!(said.iter().any(|s| s == line), "{said:?}");
    }

    #[test]
    fn bed_distribution_payloads_without_trim_reach_the_writer() {
        use crate::behind::{Behind, Joined, Target};
        use oadec_emdf::oamd::Bed;

        struct RenderTarget(RenderWriter);
        impl Target for RenderTarget {
            fn write_frames<'a>(
                &mut self,
                rows: impl Iterator<Item = &'a [i32]>,
                elements: usize,
            ) -> io::Result<()> {
                self.0.write_frames(rows, elements)
            }

            fn push_event(
                &mut self,
                event: &Event,
                truehd: Option<TrueHdEventTime>,
            ) -> io::Result<()> {
                self.0.push_event(event, truehd)
            }

            fn note_payload(&mut self, oamd: &Oamd, at: PayloadTime) {
                self.0.note_payload(oamd, at);
            }

            fn takes_payloads(&self) -> bool {
                true
            }
        }

        let mut oamd = Oamd::parse(&crate::oamd::vectors::trim_surround(6)).unwrap();
        oamd.elements.clear();
        let channels = BedChannel::from_standard(15);
        oamd.program.beds = vec![Bed {
            lfe_only: false,
            standard: true,
            channels: channels.clone(),
        }];
        let layout = oadec_render::layout("7.1.4").unwrap();
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let path = std::env::temp_dir().join(format!(
            "oadec-render-distribution-{}.pcm",
            std::process::id()
        ));
        let program = Program {
            beds: vec![channels],
            isf_objects: 0,
            isf_index: None,
            dynamic_objects: 0,
        };
        let writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        let mut behind = Behind::start(RenderTarget(writer), 1);
        let event = Event {
            id: bed_channel_id(BedChannel::Ls),
            sample_pos: 5,
            state: ElementState::Bed(BedState {
                active: true,
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 0,
                trim_bypass: false,
            }),
            previous: None,
        };
        behind.push_event_at(&event, truehd_first(5));
        oamd.program.bed_chan_distribute = true;
        behind.note_payload(
            &oamd,
            PayloadTime {
                sample: 5,
                au_start: Some(5),
            },
        );
        oamd.program.bed_chan_distribute = false;
        behind.note_payload(
            &oamd,
            PayloadTime {
                sample: 39,
                au_start: Some(39),
            },
        );
        let row = [0, 0, 0, 0, 4_194_304, 0];
        behind.write_frames(std::iter::repeat_n(&row[..], 100), 6);
        let Joined::Sink(w) = behind.join(&mut Vec::new()).unwrap() else {
            panic!("render discarded")
        };
        w.0.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let rear = |at: usize| {
            let i = (at * layout.channels() + layout.index("Lrs").unwrap()) * 4;
            f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap())
        };
        assert!((rear(0) - 0.473_123_04 / 2.0).abs() < 1e-6);
        assert_eq!(rear(32), rear(0));
        assert_eq!(rear(96), 0.0);
    }

    /// The rows arrive in pieces of any length, the renderer takes them in
    /// blocks of its own, and the file holds what one call of the renderer
    /// over the whole programme gives: rows a block apart, events between
    /// them, a row shorter than the programme (silence for the rest), and
    /// the samples above full scale counted.
    #[test]
    fn the_file_is_the_render_of_the_whole_programme() {
        let program = Program {
            beds: vec![vec![BedChannel::L]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let layout = oadec_render::layout("2.0").unwrap();
        let dir = std::env::temp_dir().join(format!("oadec-render-writer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.pcm");
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let total = 3 * BLOCK + 517;
        let rows: Vec<[i32; 2]> = (0..total)
            .map(|i| {
                let i = i as i32;
                [
                    (i * 7919) % 4_000_000 - 2_000_000,
                    (i * 104_729) % 8_000_000 - 4_000_000,
                ]
            })
            .collect();
        // the bed is louder than full scale where the object adds to it
        let rows: Vec<[i32; 2]> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| if i == 10 { [8_000_000, 8_000_000] } else { *r })
            .collect();
        let events = [
            Event {
                id: bed_channel_id(BedChannel::L),
                sample_pos: 0,
                state: ElementState::Bed(BedState {
                    active: true,
                    importance: 1.0,
                    gain: Gain::Db(0),
                    ramp: 0,
                    trim_bypass: false,
                }),
                previous: None,
            },
            object_event(0, [-1.0, 1.0, 0.0], 0),
            object_event(BLOCK as u64 - 3, [1.0, 1.0, 0.0], 700),
            object_event(2 * BLOCK as u64 + 5, [0.0, 1.0, 0.0], 0),
        ];
        let run = |path: &Path, to: &RenderTo| {
            let mut w = RenderWriter::create(path, &program, 48_000, to, None).unwrap();
            let pieces = [1, 40, BLOCK + 3, 1536, BLOCK, 2, total];
            let mut at = 0;
            let mut next_event = 0;
            for len in pieces {
                let end = (at + len).min(total);
                while next_event < events.len() && events[next_event].sample_pos < end as u64 {
                    w.push_event(&events[next_event], None).unwrap();
                    next_event += 1;
                }
                if at == 0 {
                    // a row that carries the bed alone: the object is silent
                    w.write_frames(std::iter::once(&rows[0][..1]), 1).unwrap();
                    w.write_frames(rows[1..end].iter().map(|r| &r[..]), 2)
                        .unwrap();
                } else {
                    w.write_frames(rows[at..end].iter().map(|r| &r[..]), 2)
                        .unwrap();
                }
                at = end;
            }
            w.finish().unwrap()
        };
        let done = run(&path, &to);
        assert_eq!(
            (done.frames, done.channels, done.events),
            (total as u64, 2, 4)
        );
        let written: Vec<f32> = std::fs::read(&path)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();

        let mut whole = Renderer::with_options(
            layout,
            &program_elements(&program),
            RenderOptions {
                small: SmallLayout::for_warp_mode(None),
                ..RenderOptions::default()
            },
        )
        .unwrap()
        .with_initial_ramp();
        for e in &events {
            whole.push_event(e).unwrap();
        }
        let mut input: Vec<f32> = rows
            .iter()
            .flat_map(|r| r.iter().map(|&v| v as f32 * SCALE))
            .collect();
        input[1] = 0.0;
        let mut output = vec![0.0; total * 2];
        whole.render(&input, &mut output);
        assert_eq!(written, output);
        let over = output.iter().filter(|v| v.abs() > 1.0).count();
        assert!(over > 0);
        assert!(
            done.said.iter().any(|l| l.starts_with(&format!(
                "render: {over} samples above full scale, kept in the float output (peak +"
            ))),
            "{:?}",
            done.said
        );
        let Some(Level::AboveFullScale(level)) = done.level else {
            panic!("{:?}", done.level);
        };
        let gain = 10f32.powf(level.gain_db().unwrap() as f32 / 20.0);
        assert!(output.iter().all(|v| (v * gain).abs() < 1.0));
        assert!(output.iter().any(|v| (v * gain).abs() > 0.998));
        // 2.0 is a downmix, and says of which warp mode
        assert!(
            done.said
                .iter()
                .any(|l| l.contains("the Lo/Ro of the 5.1 of warp mode warping")),
            "{:?}",
            done.said
        );

        // The same render to 24-bit integers: each sample the float one
        // by the rule of `output`, and what was clipped warned about, with
        // the gain that would have avoided it, never silently (K45); the
        // run is not failed by it.
        let ints = dir.join("r24.pcm");
        let to24 = RenderTo::speakers(
            layout,
            PcmForm {
                sample: Some(WavSample::Int24),
                ..PcmForm::of(Container::Pcm)
            },
        );
        let done24 = run(&ints, &to24);
        let written24: Vec<i32> = std::fs::read(&ints)
            .unwrap()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|b| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8)
            .collect();
        let want: Vec<(i32, bool)> = output
            .iter()
            .map(|&v| crate::output::float_to_int(v, 24))
            .collect();
        assert_eq!(written24, want.iter().map(|&(i, _)| i).collect::<Vec<_>>());
        let clipped = want.iter().filter(|&&(_, c)| c).count();
        assert!(clipped >= over, "{clipped} {over}");
        let peak = output.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let line = crate::output::Clipping {
            samples: clipped as u64,
            peak,
            bits: 24,
        }
        .said()
        .unwrap();
        assert!(
            line.starts_with(&format!("warning: {clipped} sample")),
            "{line}"
        );
        assert!(
            line.contains(" clipped to 24-bit integers (peak +"),
            "{line}"
        );
        assert!(done24.said.contains(&line), "{:?}", done24.said);
        assert!(
            !done24
                .said
                .iter()
                .any(|l| l.contains("kept in the float output")),
            "{:?}",
            done24.said
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A synthetic HRIR set: four taps an ear, a direction's left response
    /// 0.25 at a delay that grows with the azimuth, its right one 0.5 two
    /// taps later.
    fn synthetic_hrir(rate: u32) -> Hrir {
        let directions: Vec<oadec_render::Direction> = (0..24)
            .flat_map(|k| {
                [0.0, 30.0].map(|elevation| oadec_render::Direction {
                    azimuth: f64::from(k) * 15.0,
                    elevation,
                    distance: 1.0,
                })
            })
            .collect();
        let taps = 8;
        let mut samples = vec![0.0; directions.len() * taps * 2];
        for i in 0..directions.len() {
            let delay = i % 5;
            samples[(i * taps + delay) * 2] = 0.25;
            samples[(i * taps + delay + 2) * 2 + 1] = 0.5;
        }
        Hrir {
            set: oadec_render::HrirSet::new(rate, taps, directions, samples).unwrap(),
            name: "s.wav".to_string(),
            source: "made by the test".to_string(),
            license: "none
second line"
                .to_string(),
        }
    }

    /// A binaural render writes the fold of the virtual 7.1.4 render of the
    /// whole programme, whatever the rows' pieces, two channels as long as
    /// the input; it says what it folded through and the peak. A set at
    /// another rate is refused before the file is made.
    #[test]
    fn the_binaural_file_is_the_fold_of_the_whole_render() {
        let program = Program {
            beds: vec![vec![BedChannel::L, BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let dir =
            std::env::temp_dir().join(format!("oadec-render-binaural-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.pcm");
        let to = RenderTo::binaural(
            synthetic_hrir(48_000),
            Some(-2.0),
            PcmForm::of(Container::Pcm),
        );
        assert_eq!(to.name(), "binaural");
        assert_eq!(to.layout.name, "7.1.4");

        let refused = RenderWriter::create(&path, &program, 44_100, &to, None)
            .err()
            .unwrap();
        assert!(
            refused
                .to_string()
                .contains("s.wav: the HRIR set is at 48000 Hz and the stream at 44100 Hz"),
            "{refused}"
        );
        assert!(!path.exists());

        let total = 2 * BLOCK + 333;
        let rows: Vec<[i32; 3]> = (0..total)
            .map(|i| {
                let i = i as i32;
                [
                    (i * 7919) % 4_000_000 - 2_000_000,
                    (i * 3571) % 2_000_000 - 1_000_000,
                    (i * 104_729) % 8_000_000 - 4_000_000,
                ]
            })
            .collect();
        let bed = |channel| Event {
            id: bed_channel_id(channel),
            sample_pos: 0,
            state: ElementState::Bed(BedState {
                active: true,
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 0,
                trim_bypass: false,
            }),
            previous: None,
        };
        let events = [
            bed(BedChannel::L),
            bed(BedChannel::LFE),
            object_event(0, [0.3, -0.5, 0.4], 0),
            object_event(BLOCK as u64 + 9, [-1.0, -1.0, 1.0], 300),
        ];
        let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        let mut at = 0;
        let mut next_event = 0;
        for len in [5, BLOCK + 1, 77, total] {
            let end = (at + len).min(total);
            while next_event < events.len() && events[next_event].sample_pos < end as u64 {
                w.push_event(&events[next_event], None).unwrap();
                next_event += 1;
            }
            w.write_frames(rows[at..end].iter().map(|r| &r[..]), 3)
                .unwrap();
            at = end;
        }
        let done = w.finish().unwrap();
        assert_eq!((done.frames, done.channels), (total as u64, 2));
        let written: Vec<f32> = std::fs::read(&path)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();

        let layout = oadec_render::layout("7.1.4").unwrap();
        let mut whole = Renderer::new(layout, &program_elements(&program))
            .unwrap()
            .with_initial_ramp();
        for e in &events {
            whole.push_event(e).unwrap();
        }
        let input: Vec<f32> = rows
            .iter()
            .flat_map(|r| r.iter().map(|&v| v as f32 * SCALE))
            .collect();
        let mut feeds = vec![0.0; total * 12];
        whole.render(&input, &mut feeds);
        let hrir = synthetic_hrir(48_000);
        let mut fold = Binaural::new(
            layout,
            &hrir.set,
            48_000,
            BinauralOptions { lfe_db: Some(-2.0) },
        )
        .unwrap();
        let mut ears = Vec::new();
        fold.process(&feeds, &mut ears);
        fold.finish(&mut ears);
        assert_eq!(written, ears);
        let peak = ears.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.0);
        let want = [
            "render: binaural, a virtual 7.1.4 through s.wav (48 directions of 8 taps at 48000 Hz, made from made by the test; licence: none)".to_string(),
            "render: the LFE in both ears at -2 dB, through no HRIR".to_string(),
            format!(
                "render: peak {:.2} dBFS ({peak}), not limited",
                20.0 * f64::from(peak).log10()
            ),
        ];
        for line in want {
            assert!(
                done.said.contains(&line),
                "{line}
{:?}",
                done.said
            );
        }
        assert!(
            done.said[1].starts_with(
                "render: the nearest measured direction of each loudspeaker (azimuth/elevation, degrees): L 30/0 from 30/0 (0 off), R -30/0 from 330/0 (0 off), C 0/0 from 0/0 (0 off), Lrs 135/0 from 135/0 (0 off)"
            ),
            "{:?}",
            done.said
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A loudspeaker is far from its direction above 15 degrees, not at
    /// 15 as the arithmetic rounds it; one line names all that are.
    #[test]
    fn only_a_direction_above_fifteen_degrees_off_is_far() {
        let choice = |speaker, error| Choice {
            speaker,
            azimuth: 30.0,
            elevation: 0.0,
            index: 0,
            measured: oadec_render::Direction {
                azimuth: 30.0 + error,
                elevation: 0.0,
                distance: 1.0,
            },
            error,
        };
        let near = [choice("L", 0.0), choice("R", 15.0 + 1e-14)];
        assert_eq!(far_said(&near), None);
        let some = [near[0], choice("C", 15.01), near[1], choice("Ltf", 90.0)];
        assert_eq!(
            far_said(&some).unwrap(),
            "warning: the HRIR set measures no direction within 15 degrees of C (15.01 off), \
             Ltf (90 off); each is heard from the nearest one it has"
        );
        // an angle said is never the 15 it is said to be above
        let just = far_said(&[choice("L", 15.001)]).unwrap();
        assert!(just.contains(" of L (15.001 off);"), "{just}");
        assert_eq!(far_degrees(15.001), "15.001");
        assert_eq!(far_degrees(15.004_9), "15.005");
        assert_eq!(far_degrees(15.000_000_002), "15.000000002");
        assert_eq!(far_degrees(52.238_756), "52.24");
    }

    /// Rows are rendered a block at a time, not as they come: the forty
    /// frames of a TrueHD access unit wait for the rest of their block, and
    /// the block left at the end is rendered by `finish`.
    #[test]
    fn the_rows_are_rendered_a_block_at_a_time() {
        let program = Program {
            beds: vec![vec![BedChannel::L]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let dir = std::env::temp_dir().join(format!("oadec-render-block-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.pcm");
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        let row = [1_000i32];
        w.write_frames(std::iter::repeat_n(&row[..], 40), 1)
            .unwrap();
        assert_eq!(w.renderer.position(), 0);
        w.write_frames(std::iter::repeat_n(&row[..], BLOCK), 1)
            .unwrap();
        assert_eq!(w.renderer.position(), BLOCK as u64);
        let done = w.finish().unwrap();
        assert_eq!(done.frames, BLOCK as u64 + 40);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the objects are from a sample on can be told long before it is
    /// rendered, for one programme after the other, in any order of their
    /// places. At every sample the one told last holds of those that begin
    /// there or before, as where no other is told and its turn has come; the
    /// events of every one are counted once, and none comes late.
    #[test]
    fn r22_p3_beginnings_told_ahead_hold_from_their_own_samples() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let mut payload = Oamd::parse(&crate::oamd::vectors::trim_surround(6)).unwrap();
        for e in &mut payload.elements {
            if let oadec_emdf::oamd::Element::Trim(t) = &mut e.element {
                t.global_trim_mode = 1;
                t.configs.clear();
            }
        }
        let dir = std::env::temp_dir().join(format!("oadec-render-anew-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = oadec_render::layout("5.1").unwrap();
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let row = [4_194_304i32];
        // `told`: the rows there are when a beginning is told, and its sample;
        // `turn`: each is rendered up to before it is told. Each has a place
        // of its own, and every third turns the trims off.
        let render = |told: &[(usize, usize, usize)], turn: bool, rows: usize| {
            let path = dir.join(if turn { "turn.pcm" } else { "ahead.pcm" });
            let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            let mut given = 0;
            let mut upto = |w: &mut RenderWriter, to: usize| {
                let n = to.min(rows).saturating_sub(given);
                let rows = std::iter::repeat_n(&row[..], n);
                w.write_frames(rows, 1).unwrap();
                given += n;
            };
            let place = |n: usize| {
                let (x, y) = [
                    (-1.0, -1.0),
                    (1.0, -1.0),
                    (0.0, 1.0),
                    (-1.0, 1.0),
                    (1.0, 1.0),
                ][n % 5];
                [x, y, 0.0]
            };
            w.push_event(&object_event(0, [0.0; 3], 8), None).unwrap();
            for &(n, at, from) in told {
                upto(&mut w, if turn { from } else { at });
                if turn {
                    w.flush().unwrap();
                }
                let from = from as u64;
                w.begin_anew(from);
                w.push_event(&object_event(from, place(n), 8), None)
                    .unwrap();
                if n % 3 == 1 {
                    w.note_payload(&payload, from.into());
                }
            }
            upto(&mut w, rows);
            let done = w.finish().unwrap();
            let counted = (done.frames, done.events);
            assert_eq!(counted, (rows as u64, 1 + told.len() as u64), "{told:?}");
            let late = done.said.iter().any(|line| line.contains("came after"));
            (std::fs::read(&path).unwrap(), late)
        };
        let check = |told: &[(usize, usize)], rows: usize| {
            let numbered = told.iter().enumerate();
            let told: Vec<_> = (numbered.map(|(n, &(at, from))| (n, at, from))).collect();
            let holds = |s| told.iter().rev().find(|told| told.2 <= s).copied();
            let mut turns: Vec<_> = (0..rows).filter_map(holds).collect();
            turns.dedup();
            let ahead = render(&told, false, rows);
            let turns = render(&turns, true, rows);
            assert!(!turns.1, "{told:?}");
            (ahead != turns).then(|| format!("{told:?} of {rows}"))
        };
        let mut wrong = Vec::new();
        // one behind the other, at one sample, and a sample apart; the last
        // where no sample of it comes
        let told = [40, 41, 100, 100, 130, 200, 5_000].map(|from| (10, from));
        for rows in [10, 20, 60, 110, 300, 6_000] {
            wrong.extend(check(&told, rows));
        }
        // and where one comes ahead of those that wait
        for told in [
            &[100, 200, 150][..],
            &[100, 200, 100],
            &[100, 200, 80],
            &[100, 200, 200],
            &[100, 200, 300, 150],
            &[100, 200, 300, 200, 250],
            &[100, 150, 200, 170, 160, 300],
        ] {
            let told: Vec<_> = told.iter().map(|&from| (10, from)).collect();
            wrong.extend(check(&told, 400));
        }
        // the last one is rendered with its block, and another waits
        let last = BLOCK - 1;
        wrong.extend(check(
            &[(0, last), (0, BLOCK + 50), (BLOCK, BLOCK + 90)],
            BLOCK + 200,
        ));
        wrong.extend(check(
            &[(0, last), (0, BLOCK), (BLOCK, BLOCK + 1)],
            BLOCK + 200,
        ));
        // whatever the order
        let mut x = 0x9E37_79B9_u32;
        let mut next = |n: usize| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as usize % n
        };
        for _ in 0..80 {
            let mut at = [0, BLOCK - 60][next(2)];
            let told: Vec<_> = (0..2 + next(6))
                .map(|_| {
                    at += next(3) * next(30);
                    (at, at + next(150))
                })
                .collect();
            wrong.extend(check(&told, at + 200));
        }
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
        // the trims of what holds nowhere are not taken, nor counted
        for last in [200, 150, 100] {
            let path = dir.join("trims.pcm");
            let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            for from in [100, 200] {
                w.begin_anew(from);
            }
            w.note_payload(&payload, 200.into());
            w.begin_anew(last);
            w.write_frames(std::iter::repeat_n(&row[..], 300), 1)
                .unwrap();
            assert_eq!(w.trim_changes, 0, "{last}");
            w.finish().unwrap();
        }
        // nor is an event of it heard, be its sample ahead of all of them, or
        // told as lost; it is counted, as is one of an element there is not
        for last in [200, 150, 100] {
            let render = |dropped: bool| {
                let path = dir.join("events.pcm");
                let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
                w.push_event(&object_event(0, [0.0; 3], 8), None).unwrap();
                w.begin_anew(100);
                w.push_event(&object_event(100, [1.0, 1.0, 0.0], 8), None)
                    .unwrap();
                w.begin_anew(200);
                if dropped {
                    for at in [20, 200] {
                        let mut event = object_event(at, [-1.0, 1.0, 0.0], 8);
                        let ElementState::Object(state) = &mut event.state else {
                            unreachable!()
                        };
                        state.snap = true;
                        w.push_event(&event, None).unwrap();
                        event.id += 1;
                        w.push_event(&event, None).unwrap();
                    }
                }
                w.begin_anew(last);
                w.write_frames(std::iter::repeat_n(&row[..], 300), 1)
                    .unwrap();
                let left_out = w.left_out;
                let done = w.finish().unwrap();
                let lost = done.losses.count(LossKind::RenderObjectSnap);
                (std::fs::read(&path).unwrap(), done.events, left_out, lost)
            };
            let (sound, events, ..) = render(false);
            assert!(render(true) == (sound, events + 2, 2, 0), "{last}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A sample that is not a finite number stops the render with an
    /// error, and none of its block is written.
    #[test]
    fn a_sample_that_is_not_a_number_is_not_written() {
        let program = Program {
            beds: vec![vec![BedChannel::L]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let dir = std::env::temp_dir().join(format!("oadec-render-nan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("n.pcm");
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        w.write(&[0.5, -0.5], 2).unwrap();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let e = w.write(&[0.25, 0.25, 0.0, bad], 2).unwrap_err();
            assert!(
                e.to_string()
                    .contains("channel 1 of the output is not a finite number")
                    && e.to_string().contains("stops at frame 2"),
                "{e}"
            );
        }
        assert_eq!(w.frames, 1);
        drop(w);
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(dir.join("n.partial.pcm")).unwrap().len(),
            8,
            "the first frame alone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A programme of no element is refused before its file is made.
    #[test]
    fn a_programme_of_no_element_is_refused() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let dir = std::env::temp_dir().join(format!("oadec-render-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("z.pcm");
        let to = RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            PcmForm::of(Container::Pcm),
        );
        let e = RenderWriter::create(&path, &program, 48_000, &to, None).err();
        assert!(
            e.is_some_and(|e| e.to_string().contains("has no element")),
            "refused"
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 5.1.2 and 5.1.4 follow the stream's warp mode: under `normal` an
    /// object halfway along the side plays from the front and the surround
    /// alike, and under room balance and Lo/Ro from the surround alone.
    /// The render reports the positions or the fold. 7.1.4 follows none.
    #[test]
    fn the_surrounds_of_5_1_2_and_5_1_4_follow_the_warp_mode() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let dir = std::env::temp_dir().join(format!("oadec-render-warp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.pcm");
        let run = |name: &str, warp: Option<WarpMode>| -> (Vec<f32>, Vec<String>) {
            let layout = oadec_render::layout(name).unwrap();
            let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
            let mut w = RenderWriter::create(&path, &program, 48_000, &to, warp).unwrap();
            w.push_event(&object_event(0, [-1.0, 0.0, 0.0], 0), None)
                .unwrap();
            w.write_frames(std::iter::once(&[4_194_304i32][..]), 1)
                .unwrap();
            let said = w.finish().unwrap().said;
            let samples = std::fs::read(&path).unwrap();
            let samples = samples.as_chunks::<4>().0.iter();
            let said = said.into_iter().filter(|l| l.contains("warp")).collect();
            (samples.map(|b| f32::from_le_bytes(*b)).collect(), said)
        };
        for name in ["5.1.2", "5.1.4"] {
            let (back, said) = run(name, Some(WarpMode::Normal));
            assert!(back[0] > 0.2 && back[0] == back[4], "{name}: {back:?}");
            let line = |mode: &str, at: &str| {
                format!(
                    "render: warp mode {mode}, the surrounds of the {name} panned at the {at} \
                     (docs/render.md)"
                )
            };
            assert_eq!(said, [line("normal", "back")]);
            for (warp, mode) in [(None, "warping"), (Some(WarpMode::Warping), "warping")] {
                let (side, said) = run(name, warp);
                assert!(side[0] == 0.0 && side[4] > 0.3, "{name} {mode}: {side:?}");
                assert_eq!(said, [line(mode, "side")]);
            }
            let inner = if name == "5.1.2" { "7.1.2" } else { "7.1.4" };
            for mode in [WarpMode::LoRo, WarpMode::ProLogicIIx] {
                let (folded, said) = run(name, Some(mode));
                assert_eq!(folded, run(name, Some(WarpMode::Warping)).0);
                assert_eq!(
                    said,
                    [format!(
                        "render: warp mode {}, {inner} folded to {name} (docs/render.md)",
                        mode.damf_name()
                    )]
                );
            }
        }
        let (normal, said) = run("7.1.4", Some(WarpMode::Normal));
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(normal, run("7.1.4", None).0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A layout no warp mode changes does not use it, and it is not lost to
    /// it; to the 5.1 and 2.0 downmixes, and to 5.1.2 and 5.1.4, it is. The
    /// trims are lost to no layout: they are applied, or of no use.
    #[test]
    fn what_a_layout_does_not_use_is_not_lost_to_it() {
        let mut stream = LossLedger::default();
        stream.note(LossKind::WarpModeDropped, 0, 1536);
        stream.note(LossKind::TrimConfigDropped, 0, 3072);
        stream.note(LossKind::BedDistributeDropped, 0, 3072);
        stream.note(LossKind::RenderBedDistributionUnmeasured, 0, 3072);
        stream.note(LossKind::SizeAxesCollapsed, 10, 0);
        for name in ["7.1.4", "9.1.6", "7.1", "7.1.2"] {
            let to = RenderTo::speakers(
                oadec_render::layout(name).unwrap(),
                PcmForm::of(Container::Wav),
            );
            let mut l = stream.clone();
            forget_unused(&to, &mut l);
            assert_eq!(l.count(LossKind::WarpModeDropped), 0, "{name}");
            assert_eq!(l.count(LossKind::TrimConfigDropped), 0, "{name}");
            assert_eq!(l.count(LossKind::BedDistributeDropped), 0, "{name}");
            assert_eq!(
                l.count(LossKind::RenderBedDistributionUnmeasured),
                1,
                "{name}"
            );
            assert!(l.examples(LossKind::WarpModeDropped).is_empty(), "{name}");
            assert_eq!(l.count(LossKind::SizeAxesCollapsed), 1, "{name}");
        }
        for name in ["5.1", "2.0", "5.1.2", "5.1.4"] {
            let to = RenderTo::speakers(
                oadec_render::layout(name).unwrap(),
                PcmForm::of(Container::Wav),
            );
            let mut l = stream.clone();
            forget_unused(&to, &mut l);
            assert_eq!(l.count(LossKind::WarpModeDropped), 1, "{name}");
            assert_eq!(l.count(LossKind::TrimConfigDropped), 0, "{name}");
            assert_eq!(l.count(LossKind::BedDistributeDropped), 0, "{name}");
            assert_eq!(
                l.count(LossKind::RenderBedDistributionUnmeasured),
                1,
                "{name}"
            );
            assert_eq!(l.count(LossKind::SizeAxesCollapsed), 1, "{name}");
        }
    }

    /// The trims of a payload reach every object (and every bed channel
    /// rendered as one) from the payload's first sample, through the
    /// timeline as a decode pushes them: an object that stays where it is
    /// has no event after its first, and takes them all the same (round 10,
    /// review B1). A payload's trims take effect once the timeline has taken
    /// it.
    #[test]
    fn the_trims_of_a_payload_reach_every_object_from_its_start() {
        use crate::oamd::vectors as V;
        use oadec_emdf::oamd::{Element as Carried, TrimConfig, TrimElement};
        use oadec_spatial::program::Timeline;
        let dir = std::env::temp_dir().join(format!("oadec-render-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // mode 2: configuration 0 trims its surround by 3 dB, the others are
        // automatic
        let custom = Oamd::parse(&V::trim_surround(6)).unwrap();
        let with = |f: &dyn Fn(&mut TrimElement)| {
            let mut p = custom.clone();
            for e in &mut p.elements {
                if let Carried::Trim(t) = &mut e.element {
                    f(t);
                }
            }
            p
        };
        let auto = with(&|t| {
            t.global_trim_mode = 0;
            t.configs.clear();
        });
        let off = with(&|t| {
            t.global_trim_mode = 1;
            t.configs.clear();
        });
        let nine = with(&|t| {
            t.configs[1] = TrimConfig {
                surround_db: Some(-9.0),
                ..TrimConfig::default()
            };
        });
        let program = Program::from_oamd(&custom);
        const N: u64 = 1536;
        let render = |name: &str, tag: &str, container: u64, payloads: &[&Oamd]| {
            let to = RenderTo::speakers(
                oadec_render::layout(name).unwrap(),
                PcmForm::of(Container::Pcm),
            );
            let path = dir.join(format!("{name}-{tag}.pcm"));
            let mut w = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
            let mut timeline = Timeline::new(false);
            let mut events = 0;
            for (i, p) in payloads.iter().enumerate() {
                let base = i as u64 * N;
                timeline
                    .push(p, base, container, |e| {
                        events += 1;
                        w.push_event(e, None).unwrap();
                    })
                    .unwrap();
                w.note_payload(p, crate::damf::payload_start(base, container, p).into());
            }
            let rows = vec![[4_194_304i32]; (payloads.len() as u64 * N) as usize];
            w.write_frames(rows.iter().map(|r| &r[..]), 1).unwrap();
            let done = w.finish().unwrap();
            let samples: Vec<f32> = std::fs::read(&path)
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            (samples, done.said, events)
        };
        let (switched, said, events) = render("5.1", "switched", 0, &[&auto, &auto, &nine, &nine]);
        assert_eq!(events, 1, "the object does not move");
        assert!(!said.iter().any(|l| l.contains("trims")), "{said:?}");
        let (all_nine, _, _) = render("5.1", "nine", 0, &[&nine; 4]);
        let (all_auto, _, _) = render("5.1", "auto", 0, &[&auto; 4]);
        // frames of 6 channels: the change at 2N ramps over the object's
        // ramp, N; from 3N on the object is where nine's trims put it
        let frames = |v: &[f32], a: u64, b: u64| v[(6 * a) as usize..(6 * b) as usize].to_vec();
        assert_eq!(frames(&switched, 0, 2 * N), frames(&all_auto, 0, 2 * N));
        assert_eq!(
            frames(&switched, 3 * N, 4 * N),
            frames(&all_nine, 3 * N, 4 * N)
        );
        assert_ne!(
            frames(&all_nine, 3 * N, 4 * N),
            frames(&all_auto, 3 * N, 4 * N)
        );
        // a payload's first update is its container's offset and its object
        // element's sample offset after its container: its trims start there
        let mut late = nine.clone();
        for e in &mut late.elements {
            if let Carried::Object(o) = &mut e.element {
                o.timing.sample_offset = 256;
            }
        }
        let start = 2 * N + 128 + 256;
        let (switched, _, _) = render("5.1", "late", 128, &[&auto, &auto, &late, &late]);
        assert_eq!(
            frames(&switched, 2 * N, start),
            frames(&all_auto, 2 * N, start)
        );
        assert_ne!(
            frames(&switched, start, start + N),
            frames(&all_auto, start, start + N)
        );
        assert_eq!(
            frames(&switched, start + N, 4 * N),
            frames(&all_nine, start + N, 4 * N)
        );
        let (_, said, _) = render("2.0", "said", 0, &[&custom, &custom, &off]);
        let line = said.iter().find(|l| l.contains("trims")).expect("said");
        assert!(
            line.contains("1 of 2 changes")
                && line.contains("the trims of the stereo configuration")
                && line.contains("render to 2.0"),
            "{line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The degrees a run says are as short as they are exact.
    #[test]
    fn degrees_are_short() {
        assert_eq!(degrees(30.0), "30");
        assert_eq!(degrees(-135.0), "-135");
        assert_eq!(degrees(35.3), "35.3");
        assert_eq!(degrees(4.123), "4.12");
        assert_eq!(degrees(0.0), "0");
    }

    #[test]
    fn the_native_clock_only_changes_as_the_first_target_ramps_up() {
        let program = Program {
            beds: vec![],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let path =
            std::env::temp_dir().join(format!("oadec-render-startup-{}.pcm", std::process::id()));
        let layout = oadec_render::layout("2.0").unwrap();
        let to = RenderTo::speakers(layout, PcmForm::of(Container::Pcm));
        let mut writer = RenderWriter::create(&path, &program, 48_000, &to, None).unwrap();
        let first = object_event(17, [-1.0, 1.0, 0.0], 8);
        let next = object_event(47, [1.0, 1.0, 0.0], 21);
        let row = [4_194_304];
        writer
            .write_frames(std::iter::repeat_n(&row[..], 17), 1)
            .unwrap();
        writer.renderer.push_event(&first).unwrap();
        writer
            .write_frames(std::iter::repeat_n(&row[..], 30), 1)
            .unwrap();
        writer.renderer.push_event(&next).unwrap();
        writer
            .write_frames(std::iter::repeat_n(&row[..], 53), 1)
            .unwrap();
        let done = writer.finish().unwrap();
        assert_eq!(done.frames, 100);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let mut instant = Renderer::new(layout, &program_elements(&program)).unwrap();
        instant.push_event(&first).unwrap();
        instant.push_event(&next).unwrap();
        let mut expected = [0.0; 200];
        instant.render(&[0.5; 100], &mut expected);
        let expected: Vec<_> = expected.into_iter().flat_map(f32::to_le_bytes).collect();
        assert_eq!(&bytes[..17 * 8], &expected[..17 * 8]);
        for sample in 17..25 {
            let left = f32::from_le_bytes(bytes[sample * 8..sample * 8 + 4].try_into().unwrap());
            assert_eq!(left, (sample - 17) as f32 / 16.0);
        }
        assert_eq!(&bytes[25 * 8..], &expected[25 * 8..]);
    }
}
