//! The renderer: element audio and metadata events in, loudspeaker feeds out.
//!
//! Gains are computed once per metadata event (a block, in ITU-R BS.2127-1
//! terms) and the sample loop only scales and sums. Timing follows clauses 7.2
//! and 6.4.1 with an ETSI TS 103 420 update read as an ADM block whose
//! interpolation length is the update's `ramp_duration`:
//!
//! - the first event of an element takes effect at once (clause 7.2 case A),
//!   or ramps up from silence with [`Renderer::with_initial_ramp`];
//! - a later event at sample `t` with ramp `r` moves the gains linearly from
//!   the previous event's gains (at `t`) to its own (at `t + r`); a ramp of 0
//!   jumps;
//! - an event that arrives before the previous ramp has ended starts its ramp
//!   from the gains reached at that sample, which the clauses do not cover
//!   (overlapping blocks are an error in ADM);
//! - an element is silent until its first event.
//!
//! [`RampMode::Position`] is the other reading of a ramp, kept for
//! measurement: the position (and the gain factor) move linearly and the
//! panner runs at every sample of the ramp.
//!
//! An object is trimmed by where it is ([`crate::trim`]). In
//! [`BedMode::Object`], measured bed rows, including the speaker-anchored
//! rows of 9.1.6, take trim at their nominal input positions. ETSI TS 103 448
//! clause 5.3.2 trims no bed channel. [`Renderer::set_trims`] applies the
//! programme trims from the given sample, including to held elements.

use std::collections::{BTreeMap, VecDeque};

use oadec_emdf::oamd::{Bed, BedChannel, Gain};
use oadec_spatial::program::{
    BedState, ElementState, Event, FIRST_OBJECT_ID, ObjectState, Program, WarpMode, bed_channel_id,
    damf_position,
};

use crate::direct::{
    BedMode, Distribution, bed_gains_with, bed_position, is_lfe, is_wide_or_top_middle,
    measured_as_object, object_gains_with_positions, speaker_anchored_gains,
};
use crate::layout::{Layout, Speaker};
use crate::point::{LAST_STEP, PointPanner, on_player_steps};
use crate::trim::{LayoutTrim, Trims};

#[path = "gain_data.rs"]
mod gain_data;

/// What an input element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Element {
    /// A bed channel.
    Bed(BedChannel),
    /// A dynamic object.
    Object,
    /// An element the renderer does not render (an intermediate spatial
    /// format object): its audio is ignored.
    Silent,
}

/// An input element and the id its events carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElementSpec {
    /// The DAMF element id, if events address the element by one.
    pub id: Option<u32>,
    /// What the element is.
    pub kind: Element,
}

/// The elements of `program` in stream order (bed channels, ISF objects,
/// dynamic objects), with the ids the programme model gives their events.
#[must_use]
pub fn program_elements(program: &Program) -> Vec<ElementSpec> {
    let mut v: Vec<ElementSpec> = program
        .bed_channels()
        .into_iter()
        .map(|ch| ElementSpec {
            id: Some(bed_channel_id(ch)),
            kind: Element::Bed(ch),
        })
        .collect();
    v.extend((0..program.isf_objects).map(|_| ElementSpec {
        id: None,
        kind: Element::Silent,
    }));
    v.extend((0..program.dynamic_objects).map(|k| ElementSpec {
        id: Some(FIRST_OBJECT_ID + k as u32),
        kind: Element::Object,
    }));
    v
}

/// What moves linearly during a ramp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RampMode {
    /// The gain vector (BS.2127-1 clauses 6.4.1 and 7.2).
    #[default]
    Gain,
    /// The object's position and gain factor; the panner gives the gains at
    /// every sample. Beds ramp their gains either way.
    Position,
}

/// How the 5.1 and 2.0 layouts are rendered, and where the surround pair of
/// 5.1.2 and 5.1.4 is panned. The default is the downmix the documents
/// describe, [`Self::Downmix`] of [`WarpMode::Warping`], which is
/// how a programme that names no warp mode is read ([`Self::for_warp_mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmallLayout {
    /// Experimental: panned to the layout's own loudspeakers (BS.2127-1),
    /// which no document gives as the way an Atmos programme reaches 5.1 or
    /// 2.0; kept for measurement. Bed channels rendered as objects
    /// ([`BedMode::Object`]) count as measured here too, though Dolby's
    /// render of beds was measured only through the 5.1 of room balance:
    /// here they are panned on the 5.1 or 2.0 itself, unwarped, and the 2.0
    /// trims them by its own configuration (0, with its centre trim), not
    /// by the 5.1's.
    Direct,
    /// The 5.1 of the Dolby Atmos Renderer user's guide (v5.5, clause 11.2)
    /// option `mode` names, the option a programme's `warp_mode` carries;
    /// 2.0 is the guide's "Lo/Ro" downmix of that 5.1 (clause 11.2: the
    /// stereo downmixes are from the 5.1), Lo = L + C·(−3 dB) + Ls·(−3 dB),
    /// the same on the right, the LFE dropped. The 5.1 options:
    ///
    /// - [`WarpMode::Normal`], "Direct render": the panner on 5.1 itself;
    /// - [`WarpMode::Warping`], "Direct Render with room balance" (formerly
    ///   "with warp"): the same with the object's y position multiplied by 2
    ///   before rendering (ETSI TS 103 420 table 32, y from 0 at the front
    ///   wall to 1 at the back), so the back half of the room plays from the
    ///   surrounds alone;
    /// - [`WarpMode::LoRo`], "Lo/Ro": rendered to 7.1, then Ls = Lss + Lrs,
    ///   Rs = Rss + Rrs;
    /// - [`WarpMode::ProLogicIIx`], "Dolby Pro Logic IIx": rendered to 7.1,
    ///   then Ls = Lss + Lrs·(√3/2) + Rrs·(1/2) and its mirror, using
    ///   the shares measured from the consumer renderer.
    ///
    /// Bed channels rendered as objects ([`BedMode::Object`]) take the 5.1
    /// of [`WarpMode::Warping`] in the direct render modes, except for the
    /// wide and top middle pairs under [`WarpMode::Normal`]. They share the
    /// object fold under [`WarpMode::LoRo`] and [`WarpMode::ProLogicIIx`].
    /// The trim uses the output layout (5.1 for the stereo downmix) and
    /// the element's position before the warp ([`crate::trim`]).
    ///
    /// In 5.1.2 and 5.1.4, [`WarpMode::Normal`] pans objects with the
    /// surround pair at the back, as measured in round 12. Under
    /// [`WarpMode::Warping`] the pair is at the side. [`WarpMode::LoRo`]
    /// and [`WarpMode::ProLogicIIx`] fold 7.1.2 and 7.1.4, keeping the front
    /// and height rows and using the output layout's trim. The
    /// remaining layouts are rendered as [`Self::Direct`].
    Downmix(WarpMode),
}

impl Default for SmallLayout {
    fn default() -> Self {
        Self::for_warp_mode(None)
    }
}

impl SmallLayout {
    /// The downmix a programme's `warp_mode` names; a programme that names
    /// none is read as warping, as a Dolby encoder reads a DAMF set without
    /// `warpMode`.
    #[must_use]
    pub fn for_warp_mode(mode: Option<WarpMode>) -> Self {
        Self::Downmix(mode.unwrap_or(WarpMode::Warping))
    }
}

/// Choices where the documents allow more than one reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderOptions {
    /// How bed channels find their loudspeakers.
    pub bed: BedMode,
    /// What a ramp interpolates.
    pub ramp: RampMode,
    /// How 5.1 and 2.0 are reached, and the surrounds of 5.1.2 and 5.1.4.
    pub small: SmallLayout,
}

/// A level in dB as a factor.
fn db(v: f64) -> f64 {
    10f64.powf(v / 20.0)
}

/// A trim of `v` dB, 0 to about -6, as the factor the `player` render was
/// measured to apply: 2^w / 2, where w = 1 + v / (20 log10 2), with 2^w as a
/// cubic. The three numbers of the cubic 1 + a w + b w^2 + c w^3 came from the
/// measurement: a cubic fitted to the reference renderer's trim factors has
/// them to within 0.05 of 1/2^14. Four conditions, found afterwards, give the
/// same numbers. The cubic is right at w = 0, 1/2 and 1 and meets that of the
/// next octave without a kink:
///
/// - a + b + c = 1 (it is 2 at w = 1);
/// - 4a + 2b + c = 8 (√2 - 1) (it is √2 at w = 1/2);
/// - 2b + 3c = a (its slope at w = 1 is twice that at w = 0).
///
/// So a = 12 - 8√2, b = 3 - 4a and c = 3a - 2, each to the nearest 1/2^14.
fn player_trim_factor(v: f64) -> f64 {
    const SCALE: f64 = 16_384.0;
    const A: f64 = 11_244.0;
    const B: f64 = 4175.0;
    const C: f64 = 965.0;
    let w = 1.0 + v / (20.0 * std::f64::consts::LOG10_2);
    f64::midpoint(1.0, w * (A + w * (B + C * w)) / SCALE)
}

/// The layout the panner works in, the rows that take its channels to the
/// output layout, and whether object positions are warped, for
/// [`SmallLayout::Downmix`] on the small layouts.
#[derive(Debug, Clone)]
struct Fold {
    inner: &'static Layout,
    rows: Vec<Vec<f64>>,
    warp: bool,
}

fn fold_for(layout: &Layout, small: SmallLayout) -> Option<Fold> {
    let SmallLayout::Downmix(mode) = small else {
        return None;
    };
    let seven = matches!(mode, WarpMode::LoRo | WarpMode::ProLogicIIx);
    let inner = match layout.name {
        "2.0" | "5.1" if seven => "7.1",
        "2.0" | "5.1" => "5.1",
        "5.1.2" if seven => "7.1.2",
        "5.1.4" if seven => "7.1.4",
        _ => return None,
    };
    let inner = crate::layout::layout(inner).expect("a layout");
    let n = inner.channels();
    let unit = |k: usize| -> Vec<f64> { (0..n).map(|j| if j == k { 1.0 } else { 0.0 }).collect() };
    // Fold the ear level and pass the height channels through in order.
    let to_five: Vec<Vec<f64>> = if seven {
        let (same, near, far) = match mode {
            WarpMode::LoRo => (1.0, 1.0, 0.0),
            _ => (1.0, 3.0_f64.sqrt() / 2.0, 0.5),
        };
        let mut ls = vec![0.0; n];
        let mut rs = vec![0.0; n];
        (ls[6], ls[4], ls[5]) = (same, near, far);
        (rs[7], rs[5], rs[4]) = (same, near, far);
        [unit(0), unit(1), unit(2), unit(3), ls, rs]
            .into_iter()
            .chain((8..n).map(unit))
            .collect()
    } else {
        (0..n).map(unit).collect()
    };
    let rows = if layout.name != "2.0" {
        to_five
    } else {
        let a = db(-3.0);
        let row = |front: usize, surround: usize| {
            (0..n)
                .map(|k| to_five[front][k] + a * to_five[2][k] + a * to_five[surround][k])
                .collect()
        };
        vec![row(0, 4), row(1, 5)]
    };
    Some(Fold {
        inner,
        rows,
        warp: mode == WarpMode::Warping,
    })
}

/// Whether the objects of `layout` under `small` are panned with its surround
/// pair at the back of the room: 5.1.2 and 5.1.4 of [`WarpMode::Normal`].
fn surrounds_at_the_back(layout: &Layout, small: SmallLayout) -> bool {
    matches!(layout.name, "5.1.2" | "5.1.4") && small == SmallLayout::Downmix(WarpMode::Normal)
}

fn panner_target((i, speaker): (usize, &Speaker), at_the_back: bool) -> (usize, [f64; 3]) {
    match (speaker.name, speaker.position) {
        ("Ls" | "Rs", [x, _, z]) if at_the_back => (i, [x, -1.0, z]),
        (_, position) => (i, position),
    }
}

/// Whether `pos` is one the 6-bit x and y and the 4-bit z of an OAMD position
/// give at or above ear level, without a step of extended precision.
fn is_plain_position(pos: [f32; 3]) -> bool {
    let code = |v: f32, top: f32| (v * top).round().clamp(0.0, top) / top;
    let [x, y, z] = pos;
    pos == damf_position([
        code(f32::midpoint(x, 1.0), 62.0),
        code((1.0 - y) / 2.0, 62.0),
        code(z, 15.0),
    ])
}

/// Errors of the renderer.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RenderError {
    /// An event for an id no element has.
    #[error("no element has id {0}")]
    UnknownId(u32),
    /// An event for an element index out of range.
    #[error("no element {0}")]
    UnknownElement(usize),
    /// A bed state for an object, or the reverse.
    #[error("element {0} is not of the kind its event describes")]
    KindMismatch(usize),
    /// Two elements with one id (two bed instances that carry the same
    /// channel, which the DAMF and ADM writers refuse too).
    #[error("more than one element has id {0}")]
    RepeatedId(u32),
    /// An object position that is not a finite number: nothing says where
    /// it is.
    #[error("element {0} is given a position that is not a finite number")]
    NotFinitePosition(usize),
}

/// A pending gain change.
#[derive(Debug, Clone)]
struct Change {
    at: u64,
    gains: Vec<f32>,
    ramp: u64,
    /// The object's position and gain factor, for [`RampMode::Position`].
    target: Option<([f64; 3], f64)>,
    /// The state the gains are of, for a change of trims.
    state: ElementState,
}

/// Per-element gain state.
#[derive(Debug, Clone)]
struct Slot {
    kind: Element,
    started: bool,
    /// Gains at `start` and at `start + len` (and after).
    from: Vec<f32>,
    to: Vec<f32>,
    start: u64,
    len: u64,
    /// Outputs whose gain is not zero during the ramp / after it.
    ramp_outputs: Vec<usize>,
    fixed_outputs: Vec<(usize, f32)>,
    pending: VecDeque<Change>,
    /// Gains of a bed channel before any trim, with distribution off.
    bed: Vec<f64>,
    /// The bed channel's nominal position when it takes the layout trim.
    bed_trim: Option<[f32; 3]>,
    /// The replacement bed row while distribution is on.
    distributed: Option<Vec<f64>>,
    /// The end of the minimum gain ramp when distribution switches.
    distribution_until: u64,
    /// Position and gain factor at `start` and at `start + len`, when the
    /// ramp moves the position.
    from_target: Option<([f64; 3], f64)>,
    to_target: Option<([f64; 3], f64)>,
    /// The state of the last change that took effect.
    state: Option<ElementState>,
    /// The sample from which nothing before it counts
    /// ([`Renderer::begin_anew`]).
    anew: Option<u64>,
    /// It has begun anew: its next target holds from its own sample on.
    joined: bool,
    /// The state the gains were last worked out for, and those gains
    /// ([`Renderer::gains`]). Emptied where what else they depend on
    /// changes: the trims, `distributed`, and whether the player's steps are
    /// asked for and the programme's warp mode has them. The rest (the
    /// layout, the fold and its warp, the bed row) is fixed.
    known: Option<(ElementState, Vec<f32>)>,
}

impl Slot {
    fn new(kind: Element, outputs: usize, bed: Vec<f64>, bed_trim: Option<[f32; 3]>) -> Self {
        Self {
            kind,
            started: false,
            from: vec![0.0; outputs],
            to: vec![0.0; outputs],
            start: 0,
            len: 0,
            ramp_outputs: Vec::new(),
            fixed_outputs: Vec::new(),
            pending: VecDeque::new(),
            bed,
            bed_trim,
            distributed: None,
            distribution_until: 0,
            from_target: None,
            to_target: None,
            state: None,
            anew: None,
            joined: false,
            known: None,
        }
    }

    /// Whether a target of the programme that plays at sample `from` came
    /// before it: once the element is to begin anew, those before that count
    /// no more.
    fn has_target_before(&self, from: u64) -> bool {
        match self.anew {
            Some(anew) => (self.pending.iter()).any(|c| (anew..from).contains(&c.at)),
            None => self.started || self.pending.front().is_some_and(|c| c.at < from),
        }
    }

    /// Leaves where the element was and how loud: it is silent until its next
    /// target.
    fn forget(&mut self) {
        self.anew = None;
        self.joined = true;
        self.started = false;
        self.state = None;
    }

    fn gain_at(&self, c: usize, sample: u64) -> f32 {
        if sample >= self.start + self.len {
            self.to[c]
        } else {
            let p = (sample - self.start) as f32 / self.len as f32;
            self.from[c] + (self.to[c] - self.from[c]) * p
        }
    }

    fn target_at(&self, sample: u64) -> Option<([f64; 3], f64)> {
        let (to, from) = (self.to_target?, self.from_target?);
        if sample >= self.start + self.len {
            return Some(to);
        }
        let p = (sample - self.start) as f64 / self.len as f64;
        let lerp = |a: f64, b: f64| a + (b - a) * p;
        Some((
            [
                lerp(from.0[0], to.0[0]),
                lerp(from.0[1], to.0[1]),
                lerp(from.0[2], to.0[2]),
            ],
            lerp(from.1, to.1),
        ))
    }

    fn apply(&mut self, change: Change, now: u64, initial_ramp: bool) {
        let at = change.at.max(now);
        self.state = Some(change.state);
        if self.started
            && at >= self.start.saturating_add(self.len)
            && self.to_target == change.target
            && self.to == change.gains
        {
            return;
        }
        if self.started {
            let from: Vec<f32> = (0..self.to.len()).map(|c| self.gain_at(c, at)).collect();
            self.from_target = self.target_at(at);
            self.from = from;
            self.len = change.ramp;
        } else if initial_ramp {
            self.from_target = change.target.map(|(position, _)| (position, 0.0));
            self.len = change.ramp;
            self.started = true;
        } else {
            self.from.clone_from(&change.gains);
            self.from_target = change.target;
            self.len = 0;
            self.started = true;
        }
        self.to_target = change.target;
        self.to = change.gains;
        self.start = at;
        if self.len != 0 && self.to_target.is_none() && self.from == self.to {
            self.len = 0;
        }
        self.ramp_outputs.clear();
        self.ramp_outputs
            .extend((0..self.to.len()).filter(|&c| self.from[c] != 0.0 || self.to[c] != 0.0));
        self.fixed_outputs.clear();
        self.fixed_outputs.extend(
            (0..self.to.len())
                .filter(|&c| self.to[c] != 0.0)
                .map(|c| (c, self.to[c])),
        );
    }
}

/// The ramp of an element's state.
const fn ramp_of(state: &ElementState) -> u32 {
    match state {
        ElementState::Bed(s) => s.ramp,
        ElementState::Object(s) => s.ramp,
    }
}

/// Whether two states differ in their ramps at most, a position to the bit
/// (−0 is not 0). A field that is not a number is never the same.
fn same_but_ramp(a: &ElementState, b: &ElementState) -> bool {
    match (a, b) {
        (ElementState::Bed(a), ElementState::Bed(b)) => {
            let ramp = a.ramp;
            *a == BedState { ramp, ..b.clone() }
        }
        (ElementState::Object(a), ElementState::Object(b)) => {
            let ramp = a.ramp;
            a.pos.map(f32::to_bits) == b.pos.map(f32::to_bits)
                && *a == ObjectState { ramp, ..b.clone() }
        }
        _ => false,
    }
}

/// The gains of bed channel `channel` on the output `layout`, of a bed with
/// both back channels (`back_pair`) or not, before any trim, and where the
/// channel is trimmed, if it is. Under [`BedMode::Object`], where
/// [`measured_as_object`] says so, the panner at the channel's nominal
/// position, on the small layouts of a downmix (`fold`, of the downmix
/// `small`) through room balance or the surround fold. In normal mode,
/// the wide and top middle pairs use the object panner's surround positions.
/// Under [`BedMode::SpeakerAnchored`] and in the table-driven cases of
/// [`BedMode::Object`], the bed row uses
/// TS 103 448 table 6 of the output layout, or of the 5.1 of a downmix with
/// the 2.0 its Lo/Ro; otherwise, and for the LFE, the layout the panner
/// works in, folded. On 9.1.6, non-LFE channels in [`BedMode::Object`]
/// keep the speaker-anchored routing and take trim at the input position.
fn bed_row(
    layout: &Layout,
    fold: Option<&Fold>,
    small: SmallLayout,
    channel: BedChannel,
    mode: BedMode,
    back_pair: bool,
) -> (Vec<f64>, Option<[f32; 3]>) {
    let wide_or_top_middle = is_wide_or_top_middle(channel);
    let object_route = !wide_or_top_middle || matches!(small, SmallLayout::Downmix(_));
    if mode == BedMode::Object && measured_as_object(layout, channel) && object_route {
        let at = bed_position(channel);
        let normal = wide_or_top_middle && small == SmallLayout::Downmix(WarpMode::Normal);
        let balance = fold
            .filter(|_| !normal && small == SmallLayout::Downmix(WarpMode::Normal))
            .and_then(|_| fold_for(layout, SmallLayout::Downmix(WarpMode::Warping)));
        let bed_fold = balance.as_ref().or(fold);
        let inner = bed_fold.map_or(layout, |f| f.inner);
        let placed = if bed_fold.is_some_and(|f| f.warp) {
            warped(at)
        } else {
            at
        };
        let at_the_back = normal && surrounds_at_the_back(layout, small);
        let panned = object_gains_with_positions(inner, placed, |s| panner_target(s, at_the_back));
        let gains = fold_gains(bed_fold, &panned);
        return (gains, Some(at.map(|v| v as f32)));
    }
    let trim = (mode == BedMode::Object && layout.name == "9.1.6" && !is_lfe(channel))
        .then(|| bed_position(channel).map(|v| v as f32));
    let mode = if mode == BedMode::Object {
        BedMode::SpeakerAnchored
    } else {
        mode
    };
    // these routes have rows for 5.1.2 and 5.1.4 themselves
    let fold = fold.filter(|_| matches!(layout.name, "2.0" | "5.1"));
    (
        bed_row_untrimmed(layout, fold, channel, mode, back_pair),
        trim,
    )
}

/// Speaker routing of a bed channel before trim.
fn bed_row_untrimmed(
    layout: &Layout,
    fold: Option<&Fold>,
    channel: BedChannel,
    mode: BedMode,
    back_pair: bool,
) -> Vec<f64> {
    if mode == BedMode::SpeakerAnchored && !is_lfe(channel) {
        let table = fold.map_or(layout, |_| crate::layout::layout("5.1").expect("a layout"));
        if let Some(g) = speaker_anchored_gains(table, channel, back_pair) {
            if table.name == layout.name {
                return g;
            }
            // Lo/Ro of the 5.1 (L R C LFE Ls Rs)
            let a = db(-3.0);
            return vec![g[0] + a * g[2] + a * g[4], g[1] + a * g[2] + a * g[5]];
        }
    }
    let inner = fold.map_or(layout, |f| f.inner);
    fold_gains(fold, &bed_gains_with(inner, channel, mode, back_pair))
}

/// `gains` through the fold rows, or unchanged without a fold.
fn fold_gains(fold: Option<&Fold>, gains: &[f64]) -> Vec<f64> {
    match fold {
        None => gains.to_vec(),
        Some(f) => f
            .rows
            .iter()
            .map(|r| r.iter().zip(gains).map(|(a, b)| a * b).sum())
            .collect(),
    }
}

/// The warp of [`WarpMode::Warping`] on a room position: TS 103 420 y
/// (0 front .. 1 back) times 2, at most the back wall; in the renderer's
/// y (1 front .. −1 back) that is 2y − 1, at least −1.
fn warped(mut pos: [f64; 3]) -> [f64; 3] {
    pos[1] = (2.0 * pos[1] - 1.0).max(-1.0);
    pos
}

/// Clips to `[lo, hi]`.
fn clip(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

/// A programme-model position clipped to the room: TS 103 420 table B.3
/// (z at the floor or above) and BS.2127-1 clause 7.3.2.
fn room_position(pos: [f32; 3]) -> [f64; 3] {
    [
        clip(f64::from(pos[0]), -1.0, 1.0),
        clip(f64::from(pos[1]), -1.0, 1.0),
        clip(f64::from(pos[2]), 0.0, 1.0),
    ]
}

/// The linear factor of an OAMD gain (TS 103 420 clause B.2.4: applied to the
/// element's audio).
fn linear(gain: Gain) -> f64 {
    match gain {
        Gain::Db(db) => gain_data::DB_FACTORS[usize::from(db.cast_unsigned())],
        Gain::MinusInfinity => 0.0,
    }
}

/// Renders the elements of a programme to a loudspeaker layout.
#[derive(Debug, Clone)]
pub struct Renderer {
    initial_ramp: bool,
    layout: &'static Layout,
    slots: Vec<Slot>,
    ids: BTreeMap<u32, usize>,
    panner: PointPanner,
    /// The panner of the objects [`Self::takes_player_steps`] names, once
    /// [`Self::use_player_steps`] asks for it.
    player_panner: Option<PointPanner>,
    /// The programme names a warp mode the player's steps were not measured
    /// in ([`Self::set_player_warp`]).
    other_warp: bool,
    /// Output index of each loudspeaker of the panner (the non-LFE outputs).
    panned: Vec<usize>,
    scratch: Vec<f64>,
    /// The layout the panner works in and the fold from it to the output,
    /// for [`SmallLayout::Downmix`]; the beds are folded the same way.
    fold: Option<Fold>,
    /// The gains of one sample in the inner layout and folded, for
    /// [`RampMode::Position`].
    unfolded: Vec<f64>,
    folded: Vec<f64>,
    position: u64,
    late: u64,
    options: RenderOptions,
    /// How the layout is trimmed.
    trim: LayoutTrim,
    /// The trims the programme asks for.
    trims: Trims,
    bed_distribution: bool,
}

/// Requests left on ordinary routing when the bed distribution flag changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BedDistributionLoss {
    /// This layout and warp mode have no distribution rules for the request.
    pub unsupported_layout: bool,
    /// Bed instances with no measured distribution for the effective layout.
    pub unmeasured: usize,
}

impl Renderer {
    /// A renderer of `elements` (in input order) to `layout`.
    ///
    /// # Errors
    /// Two elements with one id.
    pub fn new(layout: &'static Layout, elements: &[ElementSpec]) -> Result<Self, RenderError> {
        Self::with_options(layout, elements, RenderOptions::default())
    }

    /// A renderer with the readings `options` chooses.
    ///
    /// # Errors
    /// Two elements with one id.
    pub fn with_options(
        layout: &'static Layout,
        elements: &[ElementSpec],
        options: RenderOptions,
    ) -> Result<Self, RenderError> {
        let outputs = layout.channels();
        let fold = fold_for(layout, options.small);
        let inner: &Layout = fold.as_ref().map_or(layout, |f| f.inner);
        // of the objects alone: the beds have their gains from the layout
        let at_the_back = surrounds_at_the_back(layout, options.small);
        let (panned, positions): (Vec<usize>, Vec<[f64; 3]>) = inner
            .speakers
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.lfe)
            .map(|s| panner_target(s, at_the_back))
            .unzip();
        let back_pair = [BedChannel::Lb, BedChannel::Rb]
            .iter()
            .all(|ch| elements.iter().any(|e| e.kind == Element::Bed(*ch)));
        let slots = elements
            .iter()
            .map(|e| {
                let (bed, bed_trim) = match e.kind {
                    Element::Bed(ch) => bed_row(
                        layout,
                        fold.as_ref(),
                        options.small,
                        ch,
                        options.bed,
                        back_pair,
                    ),
                    _ => (Vec::new(), None),
                };
                Slot::new(e.kind, outputs, bed, bed_trim)
            })
            .collect();
        let mut ids = BTreeMap::new();
        for (i, e) in elements.iter().enumerate() {
            if let Some(id) = e.id
                && ids.insert(id, i).is_some()
            {
                return Err(RenderError::RepeatedId(id));
            }
        }
        let scratch = vec![0.0; positions.len()];
        // the 2.0 of a downmix is trimmed as its 5.1
        let trim = LayoutTrim::of(if layout.name == "2.0" && fold.is_some() {
            crate::layout::layout("5.1").expect("a layout")
        } else {
            layout
        });
        Ok(Self {
            initial_ramp: false,
            layout,
            slots,
            ids,
            panner: PointPanner::new(positions),
            player_panner: None,
            other_warp: false,
            panned,
            scratch,
            unfolded: vec![0.0; inner.channels()],
            folded: vec![0.0; outputs],
            fold,
            position: 0,
            late: 0,
            options,
            trim,
            trims: Trims::default(),
            bed_distribution: false,
        })
    }

    /// Start each element's first target from silence over its own ramp.
    /// Set this when creating a new stream render.
    #[must_use]
    pub fn with_initial_ramp(mut self) -> Self {
        self.initial_ramp = true;
        self
    }

    /// Pans and trims objects on the position steps measured in the render of
    /// Dolby Reference Player, from the next state pushed on, where the
    /// layout and the object are of those the measurement covers: 7.1.2, 5.1.4
    /// and 5.1.2 of [`WarpMode::Warping`], and an object with nothing but a
    /// position (docs/render.md). Everything else is rendered as without this
    /// call. For a TrueHD render with the player's timing at 48 kHz.
    pub fn use_player_steps(&mut self) {
        let measured = matches!(self.layout.name, "7.1.2" | "5.1.4" | "5.1.2")
            && self.options.small == SmallLayout::Downmix(WarpMode::Warping);
        if measured && self.options.ramp == RampMode::Gain && self.player_panner.is_none() {
            let speakers = &self.layout.speakers;
            let is_side = |&k: &usize| matches!(speakers[self.panned[k]].name, "Ls" | "Rs");
            let sides: Vec<usize> = (0..self.panned.len()).filter(is_side).collect();
            self.player_panner = Some(self.panner.with_player_steps(&sides));
            for slot in &mut self.slots {
                slot.known = None;
            }
        }
    }

    /// The warp mode the programme names from sample `from` on, for a layout
    /// that is panned alike in every mode (7.1.2) and so has none in its
    /// options. The steps of [`Self::use_player_steps`] were measured under
    /// warping, which is also how a programme that names none is read: under
    /// another mode every object is rendered from its exact position. An
    /// object the steps are for moves over the ramp of its state, as after
    /// [`Self::set_trims`]; the others go on as they are.
    pub fn set_player_warp(&mut self, mode: WarpMode, from: u64) {
        let other = mode != WarpMode::Warping;
        if other == self.other_warp {
            return;
        }
        self.other_warp = other;
        for index in 0..self.slots.len() {
            self.slots[index].known = None;
            self.replace_pending_gains(
                index,
                from,
                |r, state| matches!(state, ElementState::Object(s) if r.has_player_steps(s)),
            );
        }
    }

    /// The automatic trim of an object at `[x, y, z]`, on the player's steps,
    /// as a factor. The ceiling is the last step here, though not to the panner.
    fn player_trim_at(&self, [x, y, z]: [f64; 3]) -> f64 {
        let at = [x, y, z.min(LAST_STEP)];
        player_trim_factor(self.trim.db(&Trims::Automatic, at))
    }

    /// Whether an object in state `s` is panned on the player's steps now.
    fn takes_player_steps(&self, s: &ObjectState) -> bool {
        !self.other_warp && self.has_player_steps(s)
    }

    /// Whether there are steps for an object in state `s`, whatever warp mode
    /// the programme names: the one place that says what the measurement
    /// covers of an object.
    fn has_player_steps(&self, s: &ObjectState) -> bool {
        self.player_panner.is_some()
            && self.trims == Trims::Automatic
            && s.active
            && s.gain == Gain::Db(0)
            && s.size == [0.0; 3]
            && s.zones == 0
            && s.elevation
            && !s.snap
            && !s.trim_bypass
            && s.screen_factor == 0.0
            && is_plain_position(s.pos)
    }

    /// Adds `channels` behind the elements there are, each at the place of its
    /// bed channel from the next sample on: a part of the programme that has
    /// no metadata of its own. They have no id, so no event moves them, and
    /// they take neither trim nor bed distribution.
    pub fn add_channels(&mut self, channels: &[BedChannel]) {
        let back_pair = [BedChannel::Lb, BedChannel::Rb]
            .iter()
            .all(|ch| channels.contains(ch));
        let outputs = self.layout.channels();
        for &channel in channels {
            let (gains, _) = bed_row(
                self.layout,
                self.fold.as_ref(),
                self.options.small,
                channel,
                self.options.bed,
                back_pair,
            );
            let gains: Vec<f32> = gains.iter().map(|&g| g as f32).collect();
            let mut slot = Slot::new(Element::Bed(channel), outputs, Vec::new(), None);
            slot.fixed_outputs = (0..outputs)
                .filter(|&c| gains[c] != 0.0)
                .map(|c| (c, gains[c]))
                .collect();
            slot.from.clone_from(&gains);
            slot.to = gains;
            slot.start = self.position;
            slot.started = true;
            self.slots.push(slot);
        }
    }

    /// Another programme of the same elements begins at sample `from`: from
    /// there on no element is where it was or as loud, and the first target it
    /// is given holds at once. There is no way to it from the place of an
    /// object of the programme before, and no ramp from silence either: what
    /// plays up to there is for the caller to cross over from. Events queued
    /// for `from` or later are dropped, so this comes before those of the new
    /// programme. The trims are automatic again, no warp mode is named and the
    /// beds are undistributed, as in a new renderer, and what is set of them
    /// after this is for the new programme alone. Channels of
    /// [`Self::add_channels`] play on.
    pub fn begin_anew(&mut self, from: u64) {
        self.trims = Trims::default();
        self.other_warp = false;
        self.bed_distribution = false;
        for &index in self.ids.values() {
            let slot = &mut self.slots[index];
            slot.pending.retain(|change| change.at < from);
            slot.anew = Some(from);
            slot.known = None;
            slot.distributed = None;
            slot.distribution_until = 0;
        }
    }

    /// Apply a change of the OAMD bed distribution flag, in payload order,
    /// from sample `from` on. Each bed instance is matched independently.
    /// Returns the requests left on ordinary routing, by reason.
    /// An already playing bed moves to its new row over at least 64 samples.
    /// Before the first bed event the flag selects the initial row directly.
    pub fn set_bed_distribution(
        &mut self,
        enabled: bool,
        beds: &[Bed],
        from: u64,
    ) -> BedDistributionLoss {
        if enabled == self.bed_distribution {
            return BedDistributionLoss::default();
        }
        self.bed_distribution = enabled;
        let fold_distribution = matches!(
            self.options.small,
            SmallLayout::Downmix(WarpMode::LoRo | WarpMode::ProLogicIIx)
        );
        let layout = self
            .fold
            .as_ref()
            .filter(|_| fold_distribution)
            .map_or(self.layout, |f| f.inner);
        if self.options.bed != BedMode::Object
            || !matches!(layout.name, "9.1.6" | "7.1.4" | "7.1" | "7.1.2")
        {
            // The flag was measured to leave these four downmixes unchanged.
            let measured_no_effect = self.options.bed == BedMode::Object
                && matches!(layout.name, "2.0" | "5.1" | "5.1.2" | "5.1.4")
                && matches!(
                    self.options.small,
                    SmallLayout::Downmix(WarpMode::Normal | WarpMode::Warping)
                );
            return BedDistributionLoss {
                unsupported_layout: enabled
                    && !measured_no_effect
                    && beds
                        .iter()
                        .any(|bed| bed.channels.iter().any(|&ch| !is_lfe(ch))),
                unmeasured: 0,
            };
        }

        let mut unmeasured = 0;
        for bed in beds {
            let shape = Distribution::of(&bed.channels);
            let shape = shape.filter(|shape| shape.measured_on(layout));
            if enabled && shape.is_none() && bed.channels.iter().any(|&ch| !is_lfe(ch)) {
                unmeasured += 1;
            }
            for index in 0..self.slots.len() {
                let Element::Bed(channel) = self.slots[index].kind else {
                    continue;
                };
                if !bed.channels.contains(&channel) {
                    continue;
                }
                let row = if enabled {
                    shape
                        .and_then(|shape| shape.gains(layout, channel))
                        .map(|gains| match &self.fold {
                            Some(fold) if fold_distribution => fold_gains(Some(fold), &gains),
                            _ => gains,
                        })
                } else {
                    None
                };
                let slot = &mut self.slots[index];
                if row.is_none() && slot.distributed.is_none() {
                    continue;
                }
                let from = from.max(self.position);
                // Both rows take the same trim at the source position.
                slot.distributed = row;
                slot.known = None;
                if slot.has_target_before(from) {
                    slot.distribution_until = from.saturating_add(64);
                }
                self.replace_pending_gains(index, from, |_, _| true);
            }
        }
        BedDistributionLoss {
            unsupported_layout: false,
            unmeasured,
        }
    }

    /// The trims the programme asks for from sample `from` on. Objects
    /// and bed channels with a trim position take them at `from`. Events
    /// at or after `from` use the new trims, including queued events. A
    /// held element moves to its new gains over the ramp of its state.
    /// Until this is called the trim is automatic.
    pub fn set_trims(&mut self, trims: Trims, from: u64) {
        if trims == self.trims {
            return;
        }
        let previous = std::mem::replace(&mut self.trims, trims);
        for slot in &mut self.slots {
            slot.known = None;
        }
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if slot.kind != Element::Object && slot.bed_trim.is_none() {
                continue;
            }
            // Keep the ordinary 9.1.6 bed's gain ramp when its trim is unchanged.
            if self.layout.name == "9.1.6"
                && slot.distributed.is_none()
                && slot.bed_trim.is_some_and(|at| {
                    let pos = room_position(at);
                    self.trim.db(&previous, pos) == self.trim.db(&self.trims, pos)
                })
            {
                continue;
            }
            self.replace_pending_gains(index, from, |_, _| true);
        }
    }

    /// Recompute already queued events and insert a target for a held state
    /// that `moves`.
    fn replace_pending_gains(
        &mut self,
        index: usize,
        from: u64,
        moves: impl Fn(&Self, &ElementState) -> bool,
    ) {
        // the events of a programme that ends are as they were given
        let anew = self.slots[index].anew;
        let from = anew.map_or(from, |anew| from.max(anew));
        let pending = &self.slots[index].pending;
        if !pending.is_empty() || self.slots[index].state.is_some() {
            let retrimmed: Vec<(usize, ElementState)> = pending
                .iter()
                .enumerate()
                .filter(|(_, c)| c.at >= from)
                .map(|(k, c)| (k, c.state.clone()))
                .collect();
            // the state in effect at `from`, when no event comes then
            let held = if pending.iter().any(|c| c.at == from) {
                None
            } else {
                pending
                    .iter()
                    .rev()
                    .find(|c| c.at < from && anew.is_none_or(|anew| c.at >= anew))
                    .map(|c| c.state.clone())
                    .or_else(|| {
                        let state = self.slots[index].state.clone();
                        state.filter(|_| anew.is_none())
                    })
                    .filter(|state| moves(self, state))
            };
            let distribution_until = self.slots[index].distribution_until;
            for (k, state) in retrimmed {
                let gains = self.gains(index, &state).expect("pushed already");
                let target = self.target(&state);
                let c = &mut self.slots[index].pending[k];
                c.ramp = c.ramp.max(distribution_until.saturating_sub(c.at));
                (c.gains, c.target) = (gains, target);
            }
            if let Some(state) = held {
                let gains = self.gains(index, &state).expect("pushed already");
                let mut change = Change {
                    at: from,
                    gains,
                    ramp: u64::from(ramp_of(&state)),
                    target: self.target(&state),
                    state,
                };
                change.ramp = change.ramp.max(distribution_until.saturating_sub(from));
                let pending = &mut self.slots[index].pending;
                let k = pending.partition_point(|c| c.at <= from);
                pending.insert(k, change);
            }
        }
    }

    /// The trims the programme asks for.
    #[must_use]
    pub const fn trims(&self) -> &Trims {
        &self.trims
    }

    /// How the layout is trimmed.
    #[must_use]
    pub const fn layout_trim(&self) -> LayoutTrim {
        self.trim
    }

    /// The ID and trim in dB of the bed channel in an input slot.
    #[must_use]
    pub fn bed_trim_db(&self, index: usize, trims: &Trims) -> Option<(u32, f64)> {
        let slot = self.slots.get(index)?;
        let Element::Bed(channel) = slot.kind else {
            return None;
        };
        let pos = room_position(slot.bed_trim?);
        Some((bed_channel_id(channel), self.trim.db(trims, pos)))
    }

    /// What of `trims` the render does not apply ([`LayoutTrim::unapplied`]).
    #[must_use]
    pub fn unapplied(&self, trims: &Trims) -> Vec<&'static str> {
        let folded_stereo = self.fold.is_some() && self.layout.name == "2.0";
        self.trim.unapplied(trims, folded_stereo)
    }

    /// The trim factor of an object at `pos`.
    fn trim_at(&self, pos: [f32; 3]) -> f64 {
        db(self.trim.db(&self.trims, room_position(pos)))
    }

    /// A renderer of the elements of `program` (see [`program_elements`]).
    ///
    /// # Errors
    /// A bed channel that more than one bed instance carries.
    pub fn for_program(layout: &'static Layout, program: &Program) -> Result<Self, RenderError> {
        Self::new(layout, &program_elements(program))
    }

    /// The output layout.
    #[must_use]
    pub const fn layout(&self) -> &'static Layout {
        self.layout
    }

    /// Input elements per frame.
    #[must_use]
    pub fn elements(&self) -> usize {
        self.slots.len()
    }

    /// Frames rendered so far.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.position
    }

    /// Events that arrived for a sample already rendered; they took effect at
    /// the next sample rendered.
    #[must_use]
    pub const fn late_events(&self) -> u64 {
        self.late
    }

    /// The object's clipped position and gain factor in `state`, when ramps
    /// move positions.
    fn target(&self, state: &ElementState) -> Option<([f64; 3], f64)> {
        match (self.options.ramp, state) {
            (RampMode::Position, ElementState::Object(s)) => Some((
                self.object_position(s.pos),
                if s.active {
                    linear(s.gain) * self.trim_at(s.pos)
                } else {
                    0.0
                },
            )),
            _ => None,
        }
    }

    /// Where the panner places an object at `pos`: in the room, warped when
    /// the downmix warps.
    fn object_position(&self, pos: [f32; 3]) -> [f64; 3] {
        let p = room_position(pos);
        if self.fold.as_ref().is_some_and(|f| f.warp) {
            warped(p)
        } else {
            p
        }
    }

    /// The output gains for element `index` in state `state`. A TrueHD
    /// stream repeats the state of a resting element in every payload, so
    /// the last gains are kept for the next.
    fn gains(&mut self, index: usize, state: &ElementState) -> Result<Vec<f32>, RenderError> {
        if let Some((of, gains)) = &self.slots[index].known
            && same_but_ramp(of, state)
        {
            return Ok(gains.clone());
        }
        let gains = self.work_out_gains(index, state)?;
        self.slots[index].known = Some((state.clone(), gains.clone()));
        Ok(gains)
    }

    fn work_out_gains(
        &mut self,
        index: usize,
        state: &ElementState,
    ) -> Result<Vec<f32>, RenderError> {
        let outputs = self.layout.channels();
        // the gains go with the change, which keeps them: the one allocation
        let mut g = vec![0.0f32; outputs];
        match (self.slots[index].kind, state) {
            (Element::Bed(_), ElementState::Bed(s)) => {
                let slot = &self.slots[index];
                let k = match (s.active, slot.bed_trim) {
                    (false, _) => 0.0,
                    (true, None) => linear(s.gain),
                    (true, Some(at)) => linear(s.gain) * self.trim_at(at),
                };
                let row = slot.distributed.as_ref().unwrap_or(&slot.bed);
                for (o, b) in g.iter_mut().zip(row) {
                    *o = (k * b) as f32;
                }
            }
            (Element::Object, ElementState::Object(s)) => {
                let stepped = self.takes_player_steps(s);
                let mut p = self.object_position(s.pos);
                let k = if stepped {
                    p = on_player_steps(p);
                    self.player_trim_at(p)
                } else if s.active {
                    linear(s.gain) * self.trim_at(s.pos)
                } else {
                    0.0
                };
                let panner = self.player_panner.as_mut().filter(|_| stepped);
                panner
                    .unwrap_or(&mut self.panner)
                    .gains(p, &mut self.scratch);
                let inner = &mut self.unfolded;
                inner.fill(0.0);
                for (&o, v) in self.panned.iter().zip(&self.scratch) {
                    inner[o] = k * v;
                }
                match self.fold.as_ref() {
                    None => {
                        for (o, v) in g.iter_mut().zip(inner.iter()) {
                            *o = *v as f32;
                        }
                    }
                    Some(f) => {
                        for (o, r) in g.iter_mut().zip(&f.rows) {
                            *o = r.iter().zip(inner.iter()).map(|(a, b)| a * b).sum::<f64>() as f32;
                        }
                    }
                }
            }
            (Element::Silent, _) => {}
            _ => return Err(RenderError::KindMismatch(index)),
        }
        Ok(g)
    }

    /// Queues a state for element `index` from sample `sample_pos` on.
    /// Events of an element take effect in the order of their samples, those
    /// for one sample in the order they are pushed: an event pushed after
    /// one for a later sample goes before it. One for a sample already
    /// rendered is counted ([`Self::late_events`]) and takes effect at the
    /// next sample rendered.
    ///
    /// # Errors
    /// An index out of range, a state of the other kind, or an object
    /// position that is not a finite number.
    pub fn push(
        &mut self,
        index: usize,
        sample_pos: u64,
        state: &ElementState,
    ) -> Result<(), RenderError> {
        self.queue(index, sample_pos, state, false, 0, false)
    }

    fn queue(
        &mut self,
        index: usize,
        sample_pos: u64,
        state: &ElementState,
        replace_future: bool,
        restart_after: u64,
        repeated: bool,
    ) -> Result<(), RenderError> {
        if index >= self.slots.len() {
            return Err(RenderError::UnknownElement(index));
        }
        if let ElementState::Object(s) = state
            && !s.pos.iter().all(|v| v.is_finite())
        {
            return Err(RenderError::NotFinitePosition(index));
        }
        let gains = self.gains(index, state)?;
        let target = if self.slots[index].kind == Element::Object {
            self.target(state)
        } else {
            None
        };
        let distribution_until = self.slots[index].distribution_until;
        let position = self.position;
        let ramp_at = |at: u64| {
            u64::from(ramp_of(state)).max(distribution_until.saturating_sub(at.max(position)))
        };
        if !repeated && sample_pos < self.position {
            self.late += 1;
        }
        let pending = &mut self.slots[index].pending;
        if replace_future {
            while pending.back().is_some_and(|c| c.at >= sample_pos) {
                pending.pop_back();
            }
        }
        let k = pending.partition_point(|c| c.at <= sample_pos);
        let change = Change {
            at: sample_pos,
            gains,
            ramp: ramp_at(sample_pos),
            target,
            state: state.clone(),
        };
        let restart = (restart_after != 0).then(|| {
            let at = sample_pos.saturating_add(restart_after);
            Change {
                at,
                ramp: ramp_at(at),
                ..change.clone()
            }
        });
        pending.insert(k, change);
        if let Some(restart) = restart {
            pending.push_back(restart);
        }
        Ok(())
    }

    /// Queues an event of the programme model, addressed by element id.
    ///
    /// # Errors
    /// An id no element has, a state of the other kind, or an object
    /// position that is not a finite number.
    pub fn push_event(&mut self, event: &Event) -> Result<(), RenderError> {
        self.queue_event(event, false, 0, false)
    }

    /// Queues a stream update that supersedes this element's pending
    /// targets at or after the update's sample. A nonzero `restart_after`
    /// queues the same target and full ramp again after that many samples.
    /// A timed repetition does not count as a separate late timeline event.
    ///
    /// # Errors
    /// As for [`Self::push_event`].
    pub fn push_event_replacing_future(
        &mut self,
        event: &Event,
        restart_after: u64,
        repeated: bool,
    ) -> Result<(), RenderError> {
        self.queue_event(event, true, restart_after, repeated)
    }

    fn queue_event(
        &mut self,
        event: &Event,
        replace_future: bool,
        restart_after: u64,
        repeated: bool,
    ) -> Result<(), RenderError> {
        let index = *self
            .ids
            .get(&event.id)
            .ok_or(RenderError::UnknownId(event.id))?;
        self.queue(
            index,
            event.sample_pos,
            &event.state,
            replace_future,
            restart_after,
            repeated,
        )
    }

    /// Renders the next frames: `input` holds [`Self::elements`] samples per
    /// frame (full scale 1.0), `output` receives the layout's channels per
    /// frame, overwritten.
    ///
    /// # Panics
    /// If `input` is not whole frames or `output` is not the same number of
    /// frames of the layout; with no elements, if `input` is not empty.
    pub fn render(&mut self, input: &[f32], output: &mut [f32]) {
        let n = self.slots.len();
        let outs = self.layout.channels();
        let frames = if n == 0 {
            assert!(input.is_empty(), "no input of no elements");
            output.len() / outs.max(1)
        } else {
            assert_eq!(input.len() % n, 0, "whole input frames");
            input.len() / n
        };
        assert_eq!(output.len(), frames * outs, "output frames match the input");
        output.fill(0.0);
        let pos = self.position;
        let Self {
            slots,
            panner,
            panned,
            scratch,
            fold,
            unfolded,
            folded,
            ..
        } = self;
        for (e, slot) in slots.iter_mut().enumerate() {
            let mut s = 0usize;
            while s < frames {
                let now = pos + s as u64;
                if slot.anew.is_some_and(|at| at <= now) {
                    slot.forget();
                }
                while slot.pending.front().is_some_and(|c| c.at <= now) {
                    let change = slot.pending.pop_front().expect("front exists");
                    slot.apply(change, now, self.initial_ramp && !slot.joined);
                }
                let coming = slot.pending.front().map(|c| c.at);
                let next = coming
                    .into_iter()
                    .chain(slot.anew)
                    .min()
                    .map_or(frames, |at| (at - pos).min(frames as u64) as usize);
                if !slot.started || slot.kind == Element::Silent {
                    s = next;
                    continue;
                }
                let ramp_end = slot.start + slot.len;
                if now < ramp_end {
                    let end = next.min((ramp_end - pos).min(frames as u64) as usize);
                    if slot.to_target.is_some() {
                        // the position moves: the panner at every sample
                        for i in s..end {
                            let (p, k) = slot.target_at(pos + i as u64).expect("a target");
                            panner.gains(p, scratch);
                            let x = input[i * n + e];
                            let row = &mut output[i * outs..(i + 1) * outs];
                            if let Some(f) = fold.as_ref() {
                                unfolded.fill(0.0);
                                for (&c, g) in panned.iter().zip(scratch.iter()) {
                                    unfolded[c] = k * g;
                                }
                                for (v, r) in folded.iter_mut().zip(&f.rows) {
                                    *v = r.iter().zip(unfolded.iter()).map(|(a, b)| a * b).sum();
                                }
                                for (o, f) in row.iter_mut().zip(folded.iter()) {
                                    *o += *f as f32 * x;
                                }
                            } else {
                                for (&c, g) in panned.iter().zip(scratch.iter()) {
                                    row[c] += (k * g) as f32 * x;
                                }
                            }
                        }
                        s = end;
                        continue;
                    }
                    let inv = 1.0 / slot.len as f32;
                    for i in s..end {
                        let x = input[i * n + e];
                        let p = (pos + i as u64 - slot.start) as f32 * inv;
                        let row = &mut output[i * outs..(i + 1) * outs];
                        for &c in &slot.ramp_outputs {
                            let g = slot.from[c] + (slot.to[c] - slot.from[c]) * p;
                            row[c] += g * x;
                        }
                    }
                    s = end;
                } else {
                    for i in s..next {
                        let x = input[i * n + e];
                        let row = &mut output[i * outs..(i + 1) * outs];
                        for &(c, g) in &slot.fixed_outputs {
                            row[c] += g * x;
                        }
                    }
                    s = next;
                }
            }
        }
        self.position += frames as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::bed_gains;
    use crate::layout::layout;

    #[test]
    fn integer_gain_bits_match_windows() {
        let gains = (u8::MIN..=u8::MAX)
            .map(|index| Gain::Db(index.cast_signed()))
            .chain(std::iter::once(Gain::MinusInfinity));
        let bytes = gains.flat_map(|gain| linear(gain).to_bits().to_le_bytes());
        let digest = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        // FNV-1a of the former Windows UCRT powf results, followed by +0.0 for mute.
        assert_eq!(digest, 0x377c_8ddb_484a_11c5);
    }

    fn object(pos: [f32; 3], ramp: u32) -> ElementState {
        ElementState::Object(ObjectState {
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
        })
    }

    fn bed(gain: Gain, ramp: u32) -> ElementState {
        ElementState::Bed(BedState {
            active: true,
            importance: 1.0,
            gain,
            ramp,
            trim_bypass: false,
        })
    }

    fn distribution_bed(mask: u16) -> Bed {
        Bed {
            lfe_only: mask == 4,
            standard: true,
            channels: BedChannel::from_standard(mask),
        }
    }

    /// A change of one field of an object, by name, and whether its gains
    /// follow it.
    type Field = (&'static str, bool, fn(&mut ObjectState));
    /// A setting of the renderer, by name.
    type Setting<'a> = (&'static str, &'a dyn Fn(&mut Renderer));

    /// The gains kept for a resting element are given again only for what
    /// they are of: after a change of one field, of the trims or of the bed
    /// distribution they are, to the bit, those of a renderer that never had
    /// others, on every layout and in every warp mode.
    #[test]
    fn kept_gains_are_those_of_a_new_renderer() {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let at = ObjectState {
            active: true,
            pos: [0.25, -0.5, 0.0],
            snap: false,
            elevation: true,
            zones: 0,
            size: [0.0; 3],
            importance: 1.0,
            gain: Gain::Db(-3),
            ramp: 7,
            trim_bypass: false,
            screen_factor: 0.0,
            depth_factor: 0.25,
        };
        // one field changed, and whether the gains follow it on any layout
        let objects: [Field; 16] = [
            ("x", true, |s| s.pos[0] = -0.5),
            ("y", true, |s| s.pos[1] = 0.75),
            ("z", true, |s| s.pos[2] = 0.5),
            ("-0", false, |s| s.pos[2] = -0.0),
            ("gain", true, |s| s.gain = Gain::Db(-4)),
            ("mute", true, |s| s.gain = Gain::MinusInfinity),
            ("active", true, |s| s.active = false),
            ("size", false, |s| s.size = [0.5; 3]),
            ("snap", false, |s| s.snap = true),
            ("zones", false, |s| s.zones = 3),
            ("elevation", false, |s| s.elevation = false),
            ("importance", false, |s| s.importance = f32::NAN),
            ("ramp", false, |s| s.ramp = 9),
            ("trim bypass", false, |s| s.trim_bypass = true),
            ("screen", false, |s| s.screen_factor = 1.0),
            ("depth", false, |s| s.depth_factor = 1.0),
        ];
        let mut followed = std::collections::BTreeSet::new();
        let elements = [
            spec(Element::Object),
            spec(Element::Bed(BedChannel::Ls)),
            spec(Element::Bed(BedChannel::LFE)),
        ];
        let bits = |g: Vec<f32>| g.into_iter().map(f32::to_bits).collect::<Vec<_>>();
        let configs = [TrimConfig {
            surround_db: Some(-6.0),
            height_db: Some(-2.0),
            ..TrimConfig::default()
        }; TRIM_CONFIGS];
        let distribution = distribution_bed(15);
        for layout in &crate::layout::LAYOUTS {
            for mode in [
                WarpMode::Normal,
                WarpMode::Warping,
                WarpMode::LoRo,
                WarpMode::ProLogicIIx,
            ] {
                let new = || {
                    let options = RenderOptions {
                        small: SmallLayout::Downmix(mode),
                        ..RenderOptions::default()
                    };
                    Renderer::with_options(layout, &elements, options).unwrap()
                };
                let resting = [
                    (0, ElementState::Object(at.clone())),
                    (1, bed(Gain::Db(-3), 7)),
                    (2, bed(Gain::Db(-3), 7)),
                ];
                let mut states = Vec::new();
                for (what, _, change) in objects {
                    let mut state = at.clone();
                    change(&mut state);
                    states.push((what, 0, ElementState::Object(state)));
                }
                for index in [1, 2] {
                    let state = bed(Gain::Db(-4), 7);
                    states.push(("bed gain", index, state));
                    let mut state = bed(Gain::Db(-3), 7);
                    let ElementState::Bed(s) = &mut state else {
                        unreachable!()
                    };
                    s.active = false;
                    states.push(("bed active", index, state));
                }
                let mut kept = new();
                for (what, index, state) in &states {
                    let rest = &resting[*index].1;
                    for state in [rest, rest, state, state, rest] {
                        let now = bits(kept.gains(*index, state).unwrap());
                        let fresh = bits(new().gains(*index, state).unwrap());
                        assert_eq!(now, fresh, "{} {mode:?} {what}", layout.name);
                        if now != bits(new().gains(*index, rest).unwrap()) {
                            followed.insert(*what);
                        }
                    }
                }
                let settings: [Setting; 4] = [
                    ("trims off", &|r| r.set_trims(Trims::Off, 0)),
                    ("trims given", &|r| {
                        r.set_trims(Trims::PerConfiguration(Box::new(configs)), 0);
                    }),
                    ("distribution on", &|r| {
                        r.set_bed_distribution(true, std::slice::from_ref(&distribution), 0);
                    }),
                    ("distribution off", &|r| {
                        r.set_bed_distribution(false, std::slice::from_ref(&distribution), 0);
                    }),
                ];
                let mut kept = new();
                for upto in 1..=settings.len() {
                    let gains = |r: &mut Renderer| {
                        resting
                            .each_ref()
                            .map(|(index, state)| bits(r.gains(*index, state).unwrap()))
                    };
                    let before = gains(&mut kept);
                    let (what, set) = settings[upto - 1];
                    set(&mut kept);
                    let mut fresh = new();
                    for (_, set) in &settings[..upto] {
                        set(&mut fresh);
                    }
                    let now = gains(&mut kept);
                    assert_eq!(now, gains(&mut fresh), "{} {mode:?} {what}", layout.name);
                    if now != before {
                        followed.insert(what);
                    }
                }
            }
        }
        let mut want: std::collections::BTreeSet<&str> = objects
            .iter()
            .filter(|(_, follows, _)| *follows)
            .map(|(what, ..)| *what)
            .collect();
        want.extend(["bed gain", "bed active", "trims off", "trims given"]);
        want.extend(["distribution on", "distribution off"]);
        assert_eq!(followed, want);
    }

    #[test]
    fn measured_bed_distribution_rows() {
        // Standard assignments: 5.1 = 15, back = 16, top middle = 64,
        // top corners = 160 and wide = 256.
        for (name, mask, channel, expected) in [
            (
                "9.1.6",
                15,
                BedChannel::Ls,
                &[
                    ("Lss", 0.805929780),
                    ("Lrs", 0.432809889),
                    ("Lw", 0.403921694),
                ][..],
            ),
            (
                "9.1.6",
                31,
                BedChannel::Rs,
                &[("Rss", 0.894002259), ("Rw", 0.448062479)],
            ),
            (
                "9.1.6",
                27,
                BedChannel::Ls,
                &[("Lss", 0.894002259), ("Lw", 0.448062479)],
            ),
            (
                "9.1.6",
                271,
                BedChannel::Ls,
                &[("Lss", 0.880996406), ("Lrs", 0.473123044)],
            ),
            (
                "9.1.6",
                95,
                BedChannel::Tsl,
                &[
                    ("Ltf", 0.500296354),
                    ("Ltb", 0.500296354),
                    ("Ltm", 0.706687450),
                ],
            ),
            (
                "9.1.6",
                191,
                BedChannel::Tfr,
                &[("Rtf", 0.816173673), ("Rtm", 0.577806711)],
            ),
            (
                "9.1.6",
                191,
                BedChannel::Tbl,
                &[("Ltb", 0.816173673), ("Ltm", 0.577806711)],
            ),
            ("9.1.6", 255, BedChannel::Tsl, &[("Ltm", 1.0)]),
            ("9.1.6", 511, BedChannel::Ls, &[("Lss", 1.0)]),
            (
                "7.1.4",
                175,
                BedChannel::Ls,
                &[("Lss", 0.880996406), ("Lrs", 0.473123044)],
            ),
            (
                "7.1",
                79,
                BedChannel::Ls,
                &[("Lss", 0.763423085), ("Lrs", 0.409982443)],
            ),
            (
                "7.1.2",
                271,
                BedChannel::Rs,
                &[("Rss", 0.820248365), ("Rrs", 0.440499395)],
            ),
            ("7.1.4", 191, BedChannel::Ls, &[("Lss", 1.0)]),
        ] {
            let layout = layout(name).unwrap();
            let input_bed = distribution_bed(mask);
            let program = Program {
                beds: vec![input_bed.channels.clone()],
                isf_index: None,
                isf_objects: 0,
                dynamic_objects: 0,
            };
            let mut renderer = Renderer::for_program(layout, &program).unwrap();
            let index = input_bed
                .channels
                .iter()
                .position(|&ch| ch == channel)
                .unwrap();
            assert_eq!(
                renderer.set_bed_distribution(true, &[input_bed], 0),
                BedDistributionLoss::default()
            );
            renderer.push(index, 0, &bed(Gain::Db(0), 0)).unwrap();
            let mut input = vec![0.0; renderer.elements()];
            input[index] = 1.0;
            let output = run(&mut renderer, &input);
            for (speaker, &actual) in layout.speakers.iter().zip(&output) {
                let reference = expected.iter().find(|(name, _)| *name == speaker.name);
                if let Some((_, reference)) = reference {
                    assert!(
                        (20.0 * (f64::from(actual) / reference).log10()).abs() <= 0.01,
                        "{name} {mask} {channel:?} {}: {actual} != {reference}",
                        speaker.name
                    );
                } else {
                    assert_eq!(actual, 0.0, "{name} {mask} {channel:?} {}", speaker.name);
                }
            }
        }
    }

    #[test]
    fn bed_distribution_changes_ramp_queued_and_held_gains() {
        let input_bed = distribution_bed(15);
        let program = Program {
            beds: vec![input_bed.channels.clone()],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let layout = layout("7.1.4").unwrap();
        let mut renderer = Renderer::for_program(layout, &program).unwrap();
        let state = bed(Gain::Db(0), 0);
        for at in [0, 16, 32] {
            renderer.push(4, at, &state).unwrap();
        }
        let mut input = vec![0.0; 160 * renderer.elements()];
        for row in input.chunks_exact_mut(renderer.elements()) {
            row[4] = 1.0;
        }
        assert_eq!(
            renderer.set_bed_distribution(true, std::slice::from_ref(&input_bed), 16),
            BedDistributionLoss::default()
        );
        assert_eq!(
            renderer.set_bed_distribution(false, &[input_bed], 96),
            BedDistributionLoss::default()
        );
        let output = run(&mut renderer, &input);
        let rear = |at| output[at * layout.channels() + layout.index("Lrs").unwrap()];
        assert_eq!(rear(15), 0.0);
        assert_eq!(rear(16), 0.0);
        assert!((rear(48) - 0.473_123_04 / 2.0).abs() < 1e-6);
        assert_eq!(rear(80), rear(96));
        assert!((rear(128) - rear(80) / 2.0).abs() < 1e-6);
        assert!((rear(159) - rear(80) / 64.0).abs() < 1e-6);
    }

    #[test]
    fn distribution_uses_each_bed_instance_and_only_measured_layouts() {
        let main = distribution_bed(15);
        let back = distribution_bed(16);
        let lfe = distribution_bed(512);
        let beds = [main, back, lfe];
        let program = Program {
            beds: beds.iter().map(|bed| bed.channels.clone()).collect(),
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let mut elements = program_elements(&program);
        elements[4].id = None;
        for name in ["7.1.4", "2.0", "5.1", "5.1.2", "5.1.4"] {
            let layout = layout(name).unwrap();
            let mut renderer = Renderer::new(layout, &elements).unwrap();
            let mut ordinary = renderer.clone();
            assert_eq!(
                renderer.set_bed_distribution(true, &beds, 0),
                BedDistributionLoss {
                    unsupported_layout: false,
                    unmeasured: usize::from(name == "7.1.4"),
                }
            );
            let side = bed(Gain::Db(0), 0);
            renderer.push(4, 0, &side).unwrap();
            ordinary.push(4, 0, &side).unwrap();
            let mut input = vec![0.0; renderer.elements()];
            input[4] = 1.0;
            let output = run(&mut renderer, &input);
            if name == "7.1.4" {
                assert!((output[layout.index("Lrs").unwrap()] - 0.473_123_04).abs() < 1e-6);
            } else {
                assert_eq!(output, run(&mut ordinary, &input));
            }
        }
    }

    #[test]
    fn a_direct_small_layout_has_no_measured_distribution_result() {
        let mut renderer = with_small(
            "5.1.4",
            SmallLayout::Direct,
            &[spec(Element::Bed(BedChannel::Ls))],
        );
        let result = renderer.set_bed_distribution(true, &[distribution_bed(15)], 0);
        assert!(result.unsupported_layout);
        assert_eq!(result.unmeasured, 0);
    }

    #[test]
    fn seven_without_lfe_keeps_its_ordinary_row_on_smaller_layouts() {
        let input_bed = distribution_bed(27);
        let program = Program {
            beds: vec![input_bed.channels.clone()],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        for name in ["7.1", "7.1.2", "7.1.4"] {
            let mut renderer = Renderer::for_program(layout(name).unwrap(), &program).unwrap();
            assert_eq!(
                renderer.set_bed_distribution(true, std::slice::from_ref(&input_bed), 0),
                BedDistributionLoss {
                    unsupported_layout: false,
                    unmeasured: 1,
                },
                "{name}"
            );
        }
    }

    #[test]
    fn distributed_rows_use_one_trim_at_the_input_channel_position() {
        use oadec_emdf::oamd::TrimConfig;
        let input_bed = distribution_bed(31);
        let program = Program {
            beds: vec![input_bed.channels.clone()],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let layout = layout("9.1.6").unwrap();
        let mut renderer = Renderer::for_program(layout, &program).unwrap();
        renderer.set_bed_distribution(true, std::slice::from_ref(&input_bed), 0);
        renderer.set_trims(Trims::Off, 0);
        renderer.push(4, 0, &bed(Gain::Db(0), 0)).unwrap();
        let mut input = vec![0.0; renderer.elements()];
        input[4] = 1.0;
        let flat = run(&mut renderer, &input);
        let mut configs = [TrimConfig::default(); 9];
        configs[8].surround_db = Some(-6.0);
        renderer.set_trims(Trims::PerConfiguration(Box::new(configs)), 1);
        let manual = run(&mut renderer, &input);
        for speaker in ["Lss", "Lw"] {
            let i = layout.index(speaker).unwrap();
            assert!((f64::from(manual[i] / flat[i]) - db(-6.0)).abs() < 1e-6);
        }
        // The held channel switches back to its ordinary row and retains the trim.
        renderer.set_bed_distribution(false, &[input_bed], 2);
        let output = run(&mut renderer, &input.repeat(65));
        let last = &output[64 * layout.channels()..];
        assert!((f64::from(last[layout.index("Lss").unwrap()]) - db(-6.0)).abs() < 1e-6);
        assert_eq!(last[layout.index("Lw").unwrap()], 0.0);
    }

    fn one_object(layout_name: &str) -> Renderer {
        Renderer::new(
            layout(layout_name).unwrap(),
            &[ElementSpec {
                id: Some(10),
                kind: Element::Object,
            }],
        )
        .unwrap()
    }

    fn run(r: &mut Renderer, input: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; input.len() / r.elements() * r.layout().channels()];
        r.render(input, &mut out);
        out
    }

    /// The first event takes effect at once, and nothing sounds before it.
    #[test]
    fn the_first_event_takes_effect_at_once() {
        let mut r = one_object("2.0");
        r.push(0, 4, &object([-1.0, 1.0, 0.0], 1536)).unwrap();
        let out = run(&mut r, &[1.0; 8]);
        assert_eq!(&out[..8], &[0.0; 8], "silent before the first event");
        for i in 4..8 {
            assert_eq!(out[2 * i], 1.0);
            assert_eq!(out[2 * i + 1], 0.0);
        }
    }

    #[test]
    fn an_opt_in_render_opens_from_silence_for_objects_and_lfe() {
        let layout = layout("7.1.4").unwrap();
        let elements = [
            ElementSpec {
                id: None,
                kind: Element::Object,
            },
            ElementSpec {
                id: None,
                kind: Element::Bed(BedChannel::LFE),
            },
        ];
        for ramp in [RampMode::Gain, RampMode::Position] {
            let mut r = Renderer::with_options(
                layout,
                &elements,
                RenderOptions {
                    ramp,
                    ..RenderOptions::default()
                },
            )
            .unwrap()
            .with_initial_ramp();
            assert!(run(&mut r, &[1.0; 4]).iter().all(|&v| v == 0.0));
            let left = [-1.0, 1.0, 0.0];
            r.push(0, 3, &object(left, 4)).unwrap();
            // The late LFE begins at the first writable sample and still
            // uses its complete ramp.
            r.push(1, 1, &bed(Gain::Db(0), 4)).unwrap();
            let output = run(&mut r, &[1.0; 14]);
            assert_eq!(r.late_events(), 1);
            let speaker = |speaker| {
                let channel = layout.index(speaker).unwrap();
                output
                    .chunks_exact(layout.channels())
                    .map(|frame| frame[channel])
                    .collect::<Vec<_>>()
            };
            assert_eq!(speaker("L"), [0.0, 0.0, 0.25, 0.5, 0.75, 1.0, 1.0]);
            assert_eq!(speaker("LFE"), [0.0, 0.25, 0.5, 0.75, 1.0, 1.0, 1.0]);
        }
    }

    /// A ramp starts at the old gains on its first sample and reaches the new
    /// ones after its length, linearly in between; then the gains hold.
    #[test]
    fn a_ramp_is_linear_between_its_ends() {
        let mut r = one_object("2.0");
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 10, &object([1.0, 1.0, 0.0], 4)).unwrap();
        let out = run(&mut r, &[1.0; 20]);
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let right: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
        assert_eq!(&left[..11], &[1.0; 11]);
        assert_eq!(&left[10..15], &[1.0, 0.75, 0.5, 0.25, 0.0]);
        assert_eq!(&right[10..15], &[0.0, 0.25, 0.5, 0.75, 1.0]);
        assert_eq!(&right[14..], &[1.0; 6]);
    }

    /// In the position reading a ramp from left to right keeps its power: at
    /// half way both loudspeakers get cos(pi/4); the gain reading gives 1/2.
    #[test]
    fn a_position_ramp_pans_at_every_sample() {
        let l = layout("2.0").unwrap();
        let spec = [ElementSpec {
            id: Some(10),
            kind: Element::Object,
        }];
        let options = RenderOptions {
            ramp: RampMode::Position,
            small: SmallLayout::Direct,
            ..RenderOptions::default()
        };
        let mut r = Renderer::with_options(l, &spec, options).unwrap();
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 2, &object([1.0, 1.0, 0.0], 4)).unwrap();
        let out = run(&mut r, &[1.0; 8]);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(&out[..6], &[1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
        assert!(
            (out[8] - h).abs() < 1e-6 && (out[9] - h).abs() < 1e-6,
            "{out:?}"
        );
        assert!(
            out[12].abs() < 1e-6 && (out[13] - 1.0).abs() < 1e-6,
            "{out:?}"
        );
        // a quarter of the way: x = -0.5, the cosine law
        let q = std::f32::consts::FRAC_PI_8;
        assert!((out[6] - q.cos()).abs() < 1e-6 && (out[7] - q.sin()).abs() < 1e-6);
        // an event inside the ramp starts from the position reached
        let mut r = Renderer::with_options(l, &spec, options).unwrap();
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 0, &object([1.0, 1.0, 0.0], 4)).unwrap();
        r.push(0, 2, &object([-1.0, 1.0, 0.0], 2)).unwrap();
        let out = run(&mut r, &[1.0; 4]);
        assert!(
            (out[4] - h).abs() < 1e-6 && (out[6] - q.cos()).abs() < 1e-6,
            "{out:?}"
        );
    }

    /// Splitting the input into calls of any length changes nothing.
    #[test]
    fn block_boundaries_do_not_matter() {
        let input: Vec<f32> = (0..300)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 64.0)
            .collect();
        let events = [
            (0, object([-0.3, 0.2, 0.4], 0)),
            (50, object([0.9, -0.6, 1.0], 64)),
            (90, object([0.0, 1.0, 0.0], 100)),
            (91, object([-1.0, -1.0, 0.0], 0)),
            (200, object([0.25, 0.5, 0.75], 7)),
        ];
        let mut whole = one_object("7.1.4");
        for (t, s) in &events {
            whole.push(0, *t, s).unwrap();
        }
        let a = run(&mut whole, &input);
        let mut parts = one_object("7.1.4");
        for (t, s) in &events {
            parts.push(0, *t, s).unwrap();
        }
        let mut b = Vec::new();
        for chunk in input.chunks(33) {
            b.extend(run(&mut parts, chunk));
        }
        assert_eq!(a, b);
    }

    /// An event inside a ramp starts its own ramp from where the gains are.
    #[test]
    fn an_event_inside_a_ramp_starts_from_where_it_is() {
        let mut r = one_object("2.0");
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 0, &object([1.0, 1.0, 0.0], 4)).unwrap();
        r.push(0, 2, &object([-1.0, 1.0, 0.0], 2)).unwrap();
        let out = run(&mut r, &[1.0; 6]);
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        assert_eq!(left, [1.0, 0.75, 0.5, 0.75, 1.0, 1.0]);
    }

    /// Gain, mute and inactive scale the whole gain vector.
    #[test]
    fn gain_and_activity_scale_the_element() {
        let l = layout("5.1").unwrap();
        let mut r = Renderer::new(
            l,
            &[ElementSpec {
                id: Some(4),
                kind: Element::Bed(BedChannel::Ls),
            }],
        )
        .unwrap();
        r.push(0, 0, &bed(Gain::Db(-6), 0)).unwrap();
        let mut off = bed(Gain::Db(0), 0);
        if let ElementState::Bed(b) = &mut off {
            b.active = false;
        }
        r.push(0, 1, &off).unwrap();
        r.push(0, 2, &bed(Gain::MinusInfinity, 0)).unwrap();
        let out = run(&mut r, &[1.0; 3]);
        // the side bed goes to the surround of 5.1 whole, as an object at
        // its position under room balance, trimmed there (Y = 0.5: 5/6 of
        // -3 dB)
        let ls = l.index("Ls").unwrap();
        assert!(
            (f64::from(out[ls]) - db(-6.0 - 2.5)).abs() < 1e-7,
            "{out:?}"
        );
        assert_eq!(out[0], 0.0);
        assert!(out[6..].iter().all(|v| *v == 0.0));
    }

    /// The state of an object at the position codes `x`, `y` (of 62) and `z`
    /// (of 15), counted from the left wall, the front wall and ear level.
    fn at_codes(x: f32, y: f32, z: f32) -> ObjectState {
        let pos = damf_position([x / 62.0, y / 62.0, z / 15.0]);
        let ElementState::Object(state) = object(pos, 64) else {
            unreachable!()
        };
        state
    }

    fn gains_of(r: &mut Renderer, state: &ObjectState) -> Vec<f32> {
        r.gains(0, &ElementState::Object(state.clone())).unwrap()
    }

    /// A renderer of one object that was asked for the steps of `player`.
    fn on_steps(layout_name: &str) -> Renderer {
        let mut r = one_object(layout_name);
        r.use_player_steps();
        r
    }

    /// An object at a wall or at the ceiling reaches nothing beside the
    /// loudspeakers there, though the last step is not the wall: the
    /// loudspeakers are on the steps too.
    #[test]
    fn an_object_at_a_wall_is_heard_from_there_alone_on_the_player_steps() {
        let mut r = on_steps("7.1.2");
        // L R C LFE Lrs Rrs Lss Rss Ltm Rtm
        for (codes, only) in [
            ([0.0, 0.0, 0.0], 0),
            ([62.0, 0.0, 0.0], 1),
            ([0.0, 62.0, 0.0], 4),
            ([62.0, 62.0, 0.0], 5),
            ([0.0, 31.0, 0.0], 6),
            ([62.0, 31.0, 0.0], 7),
            ([0.0, 31.0, 15.0], 8),
            ([62.0, 31.0, 15.0], 9),
        ] {
            let g = gains_of(&mut r, &at_codes(codes[0], codes[1], codes[2]));
            for (c, g) in g.into_iter().enumerate() {
                assert_eq!(g > 0.9, c == only, "{codes:?} {c}: {g}");
                assert!(c == only || g == 0.0, "{codes:?} {c}: {g}");
            }
        }
    }

    /// Whatever the measurement does not cover is panned as before, to the
    /// bit: each condition by itself, in every layout that has the steps.
    #[test]
    fn each_condition_of_the_player_steps_alone_leaves_the_old_gains() {
        for layout in ["7.1.2", "5.1.4", "5.1.2"] {
            each_condition_alone(layout);
        }
    }

    fn each_condition_alone(layout: &str) {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let bits = |g: Vec<f32>| g.into_iter().map(f32::to_bits).collect::<Vec<_>>();
        let plain = at_codes(40.0, 13.0, 4.0);
        let mut r = on_steps(layout);
        let mut old = one_object(layout);
        assert_ne!(gains_of(&mut r, &plain), gains_of(&mut old, &plain));
        type Change = fn(&mut ObjectState);
        let changes: [(&str, Change); 14] = [
            ("inactive", |s| s.active = false),
            ("gain", |s| s.gain = Gain::Db(-1)),
            ("mute", |s| s.gain = Gain::MinusInfinity),
            ("width", |s| s.size[0] = 0.1),
            ("depth", |s| s.size[1] = 0.1),
            ("height", |s| s.size[2] = 0.1),
            ("zones", |s| s.zones = 1),
            ("reserved zones", |s| s.zones = 7),
            ("elevation", |s| s.elevation = false),
            ("snap", |s| s.snap = true),
            ("trim bypass", |s| s.trim_bypass = true),
            ("screen", |s| s.screen_factor = 0.125),
            ("below ear level", |s| s.pos[2] = -4.0 / 15.0),
            ("not a code", |s| s.pos[2] = 0.3),
        ];
        for (what, change) in changes {
            let mut state = plain.clone();
            change(&mut state);
            assert_eq!(
                bits(gains_of(&mut r, &state)),
                bits(gains_of(&mut old, &state)),
                "{what}"
            );
        }
        // a step of extended precision on each axis
        for axis in 0..3 {
            let mut room = [40.0 / 62.0, 13.0 / 62.0, 4.0 / 15.0];
            room[axis] += [1.0 / 310.0, 1.0 / 310.0, 1.0 / 75.0][axis];
            let mut state = plain.clone();
            state.pos = damf_position(room);
            assert_eq!(
                bits(gains_of(&mut r, &state)),
                bits(gains_of(&mut old, &state)),
                "extended {axis}"
            );
        }
        // the trims of a programme
        for trims in [
            Trims::Off,
            Trims::PerConfiguration(Box::new([TrimConfig::default(); TRIM_CONFIGS])),
        ] {
            r.set_trims(trims.clone(), 0);
            old.set_trims(trims, 0);
            assert_eq!(gains_of(&mut r, &plain), gains_of(&mut old, &plain));
        }
        old.set_trims(Trims::Automatic, 0);
        r.set_trims(Trims::Automatic, 0);
        assert_ne!(gains_of(&mut r, &plain), gains_of(&mut old, &plain));
    }

    /// Every position code at or above ear level is one without extended
    /// precision.
    #[test]
    fn every_plain_position_code_is_known_as_one() {
        for x in 0..=62 {
            for z in 0..=15 {
                let (x, z) = (f32::from(x as u8), f32::from(z as u8));
                assert!(is_plain_position(at_codes(x, 62.0 - x, z).pos), "{x} {z}");
            }
        }
    }

    /// 7.1.2, 5.1.4 and 5.1.2 have the steps where the warp mode is warping;
    /// the other layouts, a ramp of positions and a bed do not know them.
    #[test]
    fn the_player_steps_are_of_objects_in_the_measured_layouts_alone() {
        let elements = [spec(Element::Object), spec(Element::Bed(BedChannel::Ls))];
        let state = ElementState::Object(at_codes(40.0, 13.0, 4.0));
        for layout in &crate::layout::LAYOUTS {
            for mode in [
                WarpMode::Normal,
                WarpMode::Warping,
                WarpMode::LoRo,
                WarpMode::ProLogicIIx,
            ] {
                for ramp in [RampMode::Gain, RampMode::Position] {
                    let options = RenderOptions {
                        small: SmallLayout::Downmix(mode),
                        ramp,
                        ..RenderOptions::default()
                    };
                    let mut old = Renderer::with_options(layout, &elements, options).unwrap();
                    let mut r = old.clone();
                    r.use_player_steps();
                    let same = r.gains(0, &state) == old.gains(0, &state);
                    let covered = matches!(layout.name, "7.1.2" | "5.1.4" | "5.1.2")
                        && mode == WarpMode::Warping
                        && ramp == RampMode::Gain;
                    assert_eq!(same, !covered, "{} {mode:?} {ramp:?}", layout.name);
                    let bed = bed(Gain::Db(0), 0);
                    assert_eq!(r.gains(1, &bed), old.gains(1, &bed), "{}", layout.name);
                }
            }
        }
    }

    /// An object that comes under the measurement, or leaves it, ramps from
    /// the gains it has to those of its new state.
    #[test]
    fn an_object_ramps_between_the_player_steps_and_the_old_gains() {
        let from = at_codes(40.0, 13.0, 4.0);
        let to = at_codes(9.0, 50.0, 11.0);
        let snapped = |s: &ObjectState| ObjectState {
            snap: true,
            ..s.clone()
        };
        for (layout, from, to) in ["7.1.2", "5.1.4", "5.1.2"].into_iter().flat_map(|layout| {
            [
                (layout, from.clone(), snapped(&to)),
                (layout, snapped(&from), to.clone()),
            ]
        }) {
            let outs = crate::layout::layout(layout).unwrap().channels();
            let mut old = one_object(layout);
            let mut r = on_steps(layout);
            let first = gains_of(&mut r, &from);
            let last = gains_of(&mut r, &to);
            // one end on the steps, the other not
            assert_eq!(first == gains_of(&mut old, &from), from.snap);
            assert_eq!(last == gains_of(&mut old, &to), to.snap);
            r.push(0, 0, &ElementState::Object(from)).unwrap();
            r.push(0, 32, &ElementState::Object(to)).unwrap();
            let out = run(&mut r, &[1.0; 128]);
            assert_eq!(out[..outs], first[..]);
            assert_eq!(
                out[32 * outs..33 * outs],
                first[..],
                "the ramp begins there"
            );
            for c in 0..outs {
                let half = first[c] + (last[c] - first[c]) * 0.5;
                assert!((out[64 * outs + c] - half).abs() < 1e-7, "{c}");
            }
            assert_eq!(out[96 * outs..97 * outs], last[..]);
            assert_eq!(out[127 * outs..], last[..]);
        }
    }

    /// A renderer asked for the steps while an object rests has them for the
    /// next state, though it is the one before again.
    #[test]
    fn the_player_steps_asked_for_later_are_those_of_the_next_state() {
        let state = at_codes(40.0, 13.0, 4.0);
        for layout in ["7.1.2", "5.1.4", "5.1.2"] {
            let mut r = one_object(layout);
            let old = gains_of(&mut r, &state);
            r.use_player_steps();
            let now = gains_of(&mut r, &state);
            assert_ne!(now, old, "{layout}");
            assert_eq!(now, gains_of(&mut on_steps(layout), &state), "{layout}");
        }
    }

    /// Halfway through a ramp, an object that comes under the measurement or
    /// leaves it, trims that take it off the steps, and those of a new
    /// programme all go on from the gains reached, without a jump.
    #[test]
    fn the_player_steps_come_and_go_inside_a_ramp_without_a_jump() {
        let a = at_codes(10.0, 12.0, 3.0);
        let b = at_codes(50.0, 40.0, 12.0);
        let c = at_codes(20.0, 25.0, 7.0);
        let snapped = |s: &ObjectState| ObjectState {
            snap: true,
            ..s.clone()
        };
        let state = |s: &ObjectState| ElementState::Object(s.clone());
        for layout in ["7.1.2", "5.1.4", "5.1.2"] {
            let outs = crate::layout::layout(layout).unwrap().channels();
            // half of the ramp from `from` to `to`
            let half = |from: &[f32], to: &[f32]| -> Vec<f32> {
                from.iter()
                    .zip(to)
                    .map(|(f, t)| f + (t - f) * 0.5)
                    .collect()
            };
            let near = |got: &[f32], want: &[f32], what: &str| {
                for (g, w) in got.iter().zip(want) {
                    assert!((g - w).abs() < 1e-6, "{layout} {what}: {got:?} {want:?}");
                }
            };
            for (what, from, to, last) in [
                ("leaves", a.clone(), b.clone(), snapped(&c)),
                ("comes", snapped(&a), snapped(&b), c.clone()),
            ] {
                let mut r = on_steps(layout);
                let [first, second, end] = [&from, &to, &last].map(|s| gains_of(&mut r, s));
                r.push(0, 0, &state(&from)).unwrap();
                r.push(0, 16, &state(&to)).unwrap();
                r.push(0, 48, &state(&last)).unwrap();
                let out = run(&mut r, &[1.0; 128]);
                let at = |i: usize| &out[i * outs..(i + 1) * outs];
                let middle = half(&first, &second);
                near(at(48), &middle, what);
                near(at(80), &half(&middle, &end), what);
                assert_eq!(*at(112), end[..], "{layout} {what}");
            }

            let mut r = on_steps(layout);
            let [first, second] = [&a, &b].map(|s| gains_of(&mut r, s));
            r.push(0, 0, &state(&a)).unwrap();
            r.push(0, 16, &state(&b)).unwrap();
            run(&mut r, &[1.0; 48]);
            r.set_trims(Trims::Off, 48);
            let out = run(&mut r, &[1.0; 80]);
            near(&out[..outs], &half(&first, &second), "trims");
            let mut old = one_object(layout);
            old.set_trims(Trims::Off, 0);
            assert_eq!(out[64 * outs..65 * outs], gains_of(&mut old, &b)[..]);

            // the trims are automatic again for the next programme
            let next = Event {
                id: 10,
                sample_pos: 160,
                state: state(&c),
                previous: None,
            };
            r.push(0, 128, &state(&a)).unwrap();
            run(&mut r, &[1.0; 32]);
            r.begin_anew(160);
            r.push_event(&next).unwrap();
            let out = run(&mut r, &[1.0; 2]);
            assert_eq!(out[..outs], gains_of(&mut on_steps(layout), &c)[..]);
        }
    }

    /// Where the programme names a warp mode other than warping, its objects
    /// are off the steps, in 7.1.2 as elsewhere: a held one goes over the ramp
    /// of its state, and back when the mode is warping again.
    #[test]
    fn a_warp_mode_of_the_programme_moves_a_held_object_off_the_player_steps() {
        let state = at_codes(40.0, 13.0, 4.0);
        let outs = 10;
        for mode in [WarpMode::Normal, WarpMode::ProLogicIIx, WarpMode::LoRo] {
            let mut r = on_steps("7.1.2");
            let stepped = gains_of(&mut r, &state);
            let old = gains_of(&mut one_object("7.1.2"), &state);
            r.set_player_warp(WarpMode::Warping, 0);
            r.push(0, 0, &ElementState::Object(state.clone())).unwrap();
            r.set_player_warp(WarpMode::Warping, 16);
            assert_eq!(run(&mut r, &[1.0; 32])[31 * outs..], stepped[..]);
            for (at, to, from, end) in [
                (32, mode, &stepped, &old),
                (160, WarpMode::Warping, &old, &stepped),
            ] {
                r.set_player_warp(to, at);
                let out = run(&mut r, &[1.0; 128]);
                assert_eq!(out[..outs], from[..], "{mode:?}");
                for c in 0..outs {
                    let half = from[c] + (end[c] - from[c]) * 0.5;
                    assert!((out[32 * outs + c] - half).abs() < 1e-7, "{mode:?} {c}");
                }
                assert_eq!(out[64 * outs..65 * outs], end[..], "{mode:?}");
                assert_eq!(out[127 * outs..], end[..], "{mode:?}");
            }
            // a queued state is worked out again, and the next programme
            // names no mode
            r.push(0, 300, &ElementState::Object(state.clone()))
                .unwrap();
            r.set_player_warp(mode, 290);
            assert_eq!(run(&mut r, &[1.0; 112])[111 * outs..], old[..]);
            r.begin_anew(400);
            assert_eq!(gains_of(&mut r, &state), stepped, "{mode:?}");
        }
    }

    /// An object that is on the steps in no warp mode does not notice a change
    /// of it: its ramp runs on.
    #[test]
    fn a_warp_mode_of_the_programme_leaves_the_ramps_of_other_objects() {
        let sized = |s: ObjectState| {
            ElementState::Object(ObjectState {
                size: [0.5; 3],
                ..s
            })
        };
        let play = |mut r: Renderer, mode: Option<WarpMode>| {
            r.push(0, 0, &sized(at_codes(10.0, 12.0, 3.0))).unwrap();
            r.push(0, 16, &sized(at_codes(50.0, 40.0, 12.0))).unwrap();
            let mut out = run(&mut r, &[1.0; 40]);
            if let Some(mode) = mode {
                r.set_player_warp(mode, 40);
            }
            out.extend(run(&mut r, &[1.0; 88]));
            out
        };
        assert_eq!(
            play(on_steps("7.1.2"), Some(WarpMode::Normal)),
            play(one_object("7.1.2"), None)
        );
    }

    /// Trims that come to a held object take it off the steps, and the
    /// automatic trim brings it back.
    #[test]
    fn a_change_of_trims_moves_a_held_object_off_the_player_steps() {
        let state = at_codes(40.0, 13.0, 4.0);
        let mut r = on_steps("5.1.4");
        let stepped = gains_of(&mut r, &state);
        let mut old = one_object("5.1.4");
        old.set_trims(Trims::Off, 0);
        let old = gains_of(&mut old, &state);
        r.push(0, 0, &ElementState::Object(state)).unwrap();
        assert_eq!(run(&mut r, &[1.0; 32])[31 * 10..], stepped[..]);
        r.set_trims(Trims::Off, 32);
        assert_eq!(run(&mut r, &[1.0; 128])[127 * 10..], old[..]);
        r.set_trims(Trims::Automatic, 160);
        assert_eq!(run(&mut r, &[1.0; 128])[127 * 10..], stepped[..]);
    }

    /// The gains of twelve places in the three layouts whose objects are
    /// trimmed: worked out apart from this code, by the rule docs/render.md
    /// gives, whose render agreed with the reference renderer's.
    #[test]
    fn the_trimmed_layouts_have_the_gains_of_the_measured_rule() {
        // from the left wall, the front wall and ear level
        let places: [[f64; 3]; 12] = [
            [1.0, 0.0, 0.0],
            [0.33870968222618103, 0.0, 0.13333334028720856],
            [0.33870968222618103, 0.0, 0.20000000298023224],
            [
                0.9516128897666931,
                0.016129016876220703,
                0.20000000298023224,
            ],
            [0.33870968222618103, 0.20967739820480347, 0.2666666805744171],
            [0.33870968222618103, 0.3709677457809448, 0.46666666865348816],
            [1.0, 0.4838709533214569, 0.0],
            [0.33870968222618103, 0.5, 0.20000000298023224],
            [0.33870968222618103, 0.5161290168762207, 0.6000000238418579],
            [0.33870968222618103, 0.8870967626571655, 0.3333333432674408],
            [0.33870968222618103, 0.0, 1.0],
            [1.0, 0.0, 1.0],
        ];
        #[rustfmt::skip]
        let tables: [(&str, &[&[f64]]); 3] = [
            (
                "7.1.2",
                &[
                    &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                    &[0.474684047650, 0.0, 0.855247966127, 0.0, 0.0, 0.0, 0.0, 0.0, 0.198956091858, 0.060352670649],
                    &[0.461533257375, 0.0, 0.831553918071, 0.0, 0.0, 0.0, 0.0, 0.0, 0.295727891529, 0.089708075145],
                    &[0.0, 0.936722097457, 0.143459034982, 0.0, 0.0, 0.0, 0.003651470759, 0.047964339093, 0.0, 0.308324684122],
                    &[0.337816638659, 0.0, 0.608651153472, 0.0, 0.0, 0.0, 0.464371547507, 0.273374682701, 0.375057312863, 0.113772392020],
                    &[0.131068289502, 0.0, 0.236148420355, 0.0, 0.0, 0.0, 0.542382965461, 0.319299862107, 0.590140435140, 0.179017143862],
                    &[0.0, 0.047309138355, 0.0, 0.0, 0.0, 0.0, 0.0, 0.932001980455, 0.0, 0.0],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.763063245227, 0.449213940140, 0.275336328737, 0.083522362199],
                    &[0.0, 0.0, 0.0, 0.0, 0.023569007816, 0.013875031896, 0.464287021562, 0.273324922432, 0.710545233878, 0.215541540250],
                    &[0.0, 0.0, 0.0, 0.0, 0.642322457500, 0.378134058716, 0.237863006796, 0.140029518084, 0.439150199920, 0.133214756751],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.878278975187, 0.266423014405],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.917799096132],
                ],
            ),
            (
                "5.1.4",
                &[
                    &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                    &[0.474684047650, 0.0, 0.855247966127, 0.0, 0.0, 0.0, 0.198956091858, 0.060352670649, 0.0, 0.0],
                    &[0.461532655280, 0.0, 0.831552833266, 0.0, 0.0, 0.0, 0.295727505736, 0.089707958117, 0.0, 0.0],
                    &[0.0, 0.934567861247, 0.143129113601, 0.0, 0.003643184623, 0.047855495555, 0.0, 0.307615635450, 0.0, 0.0],
                    &[0.325487785641, 0.0, 0.586438006599, 0.0, 0.447442568439, 0.263408623613, 0.361374959554, 0.109621895520, 0.0, 0.0],
                    &[0.120732535660, 0.0, 0.217526281070, 0.0, 0.499660890789, 0.294149454700, 0.502265568132, 0.152360594383, 0.208045210233, 0.063109824565],
                    &[0.0, 0.044094131623, 0.0, 0.0, 0.0, 0.869462187251, 0.0, 0.0, 0.0, 0.0],
                    &[0.0, 0.0, 0.0, 0.0, 0.710198677277, 0.418092665448, 0.181204026324, 0.054967640442, 0.181204026324, 0.054967640442],
                    &[0.0, 0.0, 0.0, 0.0, 0.426465556909, 0.251059495202, 0.437715753013, 0.132779622039, 0.482989986702, 0.146513410682],
                    &[0.0, 0.0, 0.0, 0.0, 0.628344231286, 0.369905102449, 0.0, 0.0, 0.402857673350, 0.122205539176],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.805698362131, 0.244405926140, 0.0, 0.0],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.841952556545, 0.0, 0.0],
                ],
            ),
            (
                "5.1.2",
                &[
                    &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                    &[0.474684047650, 0.0, 0.855247966127, 0.0, 0.0, 0.0, 0.198956091858, 0.060352670649],
                    &[0.461532053186, 0.0, 0.831551748461, 0.0, 0.0, 0.0, 0.295727119944, 0.089707841088],
                    &[0.0, 0.932418242860, 0.142799899440, 0.0, 0.003634804861, 0.047745422165, 0.0, 0.306908082523],
                    &[0.313584513910, 0.0, 0.564991638244, 0.0, 0.431079341581, 0.253775621819, 0.348159273651, 0.105612961029],
                    &[0.111186280308, 0.0, 0.200326597377, 0.0, 0.460152978304, 0.270891218709, 0.500662357983, 0.151874265901],
                    &[0.0, 0.041124783840, 0.0, 0.0, 0.0, 0.810911638162, 0.0, 0.0],
                    &[0.0, 0.0, 0.0, 0.0, 0.660821484147, 0.389024401948, 0.238444404882, 0.072331319446],
                    &[0.0, 0.0, 0.0, 0.0, 0.391092102581, 0.230235207183, 0.597757963702, 0.181327895889],
                    &[0.0, 0.0, 0.0, 0.0, 0.576225823110, 0.339223090654, 0.369442389798, 0.112069123729],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.738871661779, 0.224134268212],
                    &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.772118839795],
                ],
            ),
        ];
        for (layout, rows) in tables {
            let mut r = on_steps(layout);
            for (place, row) in places.iter().zip(rows) {
                let [x, y, z] = *place;
                let pos = [2.0 * x - 1.0, 1.0 - 2.0 * y, z].map(|v| v as f32);
                r.gains(0, &object(pos, 0)).unwrap();
                for (c, (got, want)) in r.unfolded.iter().zip(*row).enumerate() {
                    assert!((got - want).abs() < 1e-11, "{layout} {place:?} {c}: {got}");
                }
            }
        }
    }

    /// The cubic meets its four conditions as near as its numbers, each to the
    /// nearest 1/2^14, let it: it is 1, the square root of 2 and 2 at w = 0,
    /// 1/2 and 1, and its slope at 1 is twice that at 0. The numbers are those
    /// the conditions give.
    #[test]
    fn the_cubic_of_the_trim_is_the_one_its_conditions_give() {
        let step = 1.0 / 16_384.0;
        let cubic = |w: f64| 2.0 * player_trim_factor(20.0 * 2f64.log10() * (w - 1.0));
        let slope = |w: f64| (cubic(w + 1e-4) - cubic(w - 1e-4)) / 2e-4;
        assert!((cubic(0.0) - 1.0).abs() < 1e-14);
        assert!((cubic(0.5) - 2f64.sqrt()).abs() < 0.11 * step);
        assert!((cubic(1.0) - 2.0).abs() < 1e-14);
        assert!((slope(1.0) - 2.0 * slope(0.0)).abs() < 1.01 * step);
        // the numbers, from the conditions and in the function
        let a = 12.0 - 8.0 * 2f64.sqrt();
        let [a, b, c] = [a, 3.0 - 4.0 * a, 3.0 * a - 2.0].map(|v| (v * 16_384.0).round());
        assert_eq!([a, b, c], [11_244.0, 4175.0, 965.0]);
        assert!((slope(0.0) - 11_244.0 * step).abs() < 1e-8);
        for w in [0.25, 0.75] {
            let want = 1.0 + (11_244.0 * w + 4175.0 * w * w + 965.0 * w * w * w) * step;
            assert!((cubic(w) - want).abs() < 1e-14, "{w}");
        }
    }

    /// At the ceiling of the front wall the trim is short of its whole by the
    /// step the ceiling is at to it, while the panner has the object at the
    /// ceiling: nothing of it at ear level.
    #[test]
    fn the_ceiling_is_the_last_step_to_the_trim_alone() {
        let state = at_codes(0.0, 0.0, 15.0);
        // the factors of -0.75, -1.5 and -2.25 dB, first a step short of the
        // whole and then whole, worked out apart from this code
        for (layout, top, want, whole) in [
            ("7.1.2", 8, 0.917_799_096_131_572_7, 0.917_796_083_676_990_4),
            ("5.1.4", 6, 0.841_952_556_545_352_7, 0.841_947_003_433_187_6),
            ("5.1.2", 6, 0.772_118_839_795_241_8, 0.772_111_178_733_194_6),
        ] {
            let mut r = on_steps(layout);
            gains_of(&mut r, &state);
            for (c, g) in r.unfolded.iter().enumerate() {
                let want = if c == top { want } else { 0.0 };
                assert!((g - want).abs() < 1e-15, "{layout} {c}: {g}");
            }
            assert!(r.unfolded[top] > whole + 1e-6, "{layout}");
        }
    }

    /// The side pair of 5.1.2 and 5.1.4 is reached half a step before the
    /// middle of the room, at ear level alone; that of 7.1.2 at the middle.
    #[test]
    fn the_side_pair_of_5_1_is_half_a_step_before_the_middle() {
        use std::f64::consts::FRAC_PI_2;
        // 10/62 of the way back, 5285 steps
        let y = 5285.0 / 32_768.0;
        for (layout, side) in [
            ("7.1.2", 0.5),
            ("5.1.4", 32_767.0 / 65_536.0),
            ("5.1.2", 32_767.0 / 65_536.0),
        ] {
            let mut r = on_steps(layout);
            gains_of(&mut r, &at_codes(0.0, 10.0, 0.0));
            // both share one trim
            let got = r.unfolded[if layout == "7.1.2" { 6 } else { 4 }] / r.unfolded[0];
            let want = (y / side * FRAC_PI_2).tan();
            assert!((got - want).abs() < 1e-14, "{layout}: {got} {want}");
        }
        // the top layer has its own rows: 16/62 is 528 of 16912 steps in
        let mut r = on_steps("5.1.4");
        gains_of(&mut r, &at_codes(0.0, 16.0, 15.0));
        let want = (528.0 / 16_912.0 * FRAC_PI_2).tan();
        assert!((r.unfolded[8] / r.unfolded[6] - want).abs() < 1e-14);
    }

    /// The programme model's ids reach the right element, ISF objects are
    /// silent, and an event of the wrong kind or id is refused.
    #[test]
    fn events_find_their_element_by_id() {
        let program = Program {
            beds: vec![vec![BedChannel::L, BedChannel::LFE]],
            isf_index: Some(0),
            isf_objects: 1,
            dynamic_objects: 1,
        };
        let l = layout("5.1").unwrap();
        let mut r = Renderer::for_program(l, &program).unwrap();
        assert_eq!(r.elements(), 4);
        let ev = |id, state| Event {
            id,
            sample_pos: 0,
            state,
            previous: None,
        };
        r.push_event(&ev(0, bed(Gain::Db(0), 0))).unwrap();
        r.push_event(&ev(3, bed(Gain::Db(0), 0))).unwrap();
        r.push_event(&ev(10, object([1.0, -1.0, 0.0], 0))).unwrap();
        assert_eq!(
            r.push_event(&ev(11, object([0.0; 3], 0))),
            Err(RenderError::UnknownId(11))
        );
        assert_eq!(
            r.push_event(&ev(10, bed(Gain::Db(0), 0))),
            Err(RenderError::KindMismatch(3))
        );
        assert_eq!(
            r.push(9, 0, &bed(Gain::Db(0), 0)),
            Err(RenderError::UnknownElement(9))
        );
        // L bed 1, LFE 2, ISF 4 (ignored), object 8, trimmed at the back
        let out = run(&mut r, &[1.0, 2.0, 4.0, 8.0]);
        let back = 8.0 * 10f64.powf(-3.0 / 20.0);
        assert!(near(&out, &[1.0, 0.0, 0.0, 2.0, 0.0, back]), "{out:?}");
    }

    /// A late event is counted and takes effect at the next rendered sample.
    #[test]
    fn late_events_are_counted() {
        let mut r = one_object("2.0");
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        run(&mut r, &[1.0; 4]);
        r.push(0, 2, &object([1.0, 1.0, 0.0], 0)).unwrap();
        assert_eq!(r.late_events(), 1);
        let out = run(&mut r, &[1.0; 2]);
        assert_eq!(out, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(r.position(), 6);
    }

    /// Positions outside the room are clipped to it, and a height below the
    /// floor to the floor.
    #[test]
    fn positions_are_clipped_to_the_room() {
        let mut r = one_object("7.1.4");
        r.push(0, 0, &object([-1.5, 1.2, -0.5], 0)).unwrap();
        let out = run(&mut r, &[1.0]);
        let l = layout("7.1.4").unwrap().index("L").unwrap();
        for (c, v) in out.iter().enumerate() {
            assert!((v - if c == l { 1.0 } else { 0.0 }).abs() < 1e-7, "{c} {v}");
        }
    }

    fn object_with(pos: [f32; 3], ramp: u32, gain: Gain, active: bool) -> ElementState {
        let mut s = object(pos, ramp);
        if let ElementState::Object(o) = &mut s {
            o.gain = gain;
            o.active = active;
        }
        s
    }

    fn near(a: &[f32], b: &[f64]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(x, y)| (f64::from(*x) - y).abs() < 1e-6)
    }

    fn spec(kind: Element) -> ElementSpec {
        ElementSpec { id: None, kind }
    }

    /// A renderer of the fold alone: the trims are off.
    fn with_small(layout_name: &str, small: SmallLayout, elements: &[ElementSpec]) -> Renderer {
        let mut r = Renderer::with_options(
            layout(layout_name).unwrap(),
            elements,
            RenderOptions {
                small,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        r.set_trims(Trims::Off, 0);
        r
    }

    fn object_gains(layout_name: &str, small: SmallLayout, pos: [f32; 3]) -> Vec<f32> {
        let mut r = with_small(layout_name, small, &[spec(Element::Object)]);
        r.push(0, 0, &object(pos, 0)).unwrap();
        run(&mut r, &[1.0])
    }

    const H: f64 = std::f64::consts::FRAC_1_SQRT_2;

    /// The four 5.1 options of the guide: the direct render pans a side
    /// object between L and Ls; room balance (the warp) puts the back half
    /// of the room on the surrounds alone and leaves the front; Lo/Ro and
    /// Pro Logic IIx render 7.1 and fold its surround pairs.
    #[test]
    fn the_5_1_downmix_options() {
        use WarpMode::{LoRo, Normal, ProLogicIIx, Warping};
        let g = |mode, p| object_gains("5.1", SmallLayout::Downmix(mode), p);
        assert!(near(
            &g(Normal, [-1.0, 0.0, 0.0]),
            &[H, 0.0, 0.0, 0.0, H, 0.0]
        ));
        assert!(near(
            &g(Warping, [-1.0, 0.0, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        ));
        assert!(near(
            &g(Warping, [1.0, -0.5, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 0.0, 1.0]
        ));
        assert!(near(
            &g(Warping, [-1.0, 0.5, 0.0]),
            &[H, 0.0, 0.0, 0.0, H, 0.0]
        ));
        assert!(near(
            &g(Warping, [0.0, 1.0, 0.0]),
            &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]
        ));
        assert!(near(
            &g(LoRo, [-1.0, 0.0, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        ));
        assert!(near(
            &g(LoRo, [-1.0, -0.5, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 2.0 * H, 0.0]
        ));
        let (near_, far) = (0.866_025_403_784_438_6, 0.5);
        assert!(near(
            &g(ProLogicIIx, [-1.0, -1.0, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, near_, far]
        ));
        assert!(near(
            &g(ProLogicIIx, [1.0, 0.0, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 0.0, 1.0]
        ));
        assert_eq!(
            SmallLayout::for_warp_mode(None),
            SmallLayout::Downmix(Warping)
        );
        // the documented downmix is the default; panning to 5.1 or 2.0
        // directly is asked for
        assert_eq!(SmallLayout::default(), SmallLayout::Downmix(Warping));
        assert_eq!(
            RenderOptions::default().small,
            SmallLayout::Downmix(Warping)
        );
        assert_eq!(
            SmallLayout::for_warp_mode(Some(Normal)),
            SmallLayout::Downmix(Normal)
        );
    }

    #[test]
    fn lo_ro_folds_height_layouts_during_a_position_ramp() {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let options = RenderOptions {
            ramp: RampMode::Position,
            small: SmallLayout::Downmix(WarpMode::LoRo),
            ..RenderOptions::default()
        };
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[1].surround_db = Some(-3.0);
        configs[4].surround_db = Some(-6.0);
        configs[7].surround_db = Some(-9.0);
        for (name, trim) in [("5.1.2", -6.0), ("5.1.4", -9.0)] {
            let target = layout(name).unwrap();
            let mut r = Renderer::with_options(target, &[spec(Element::Object)], options).unwrap();
            r.set_trims(Trims::PerConfiguration(Box::new(configs)), 0);
            r.push(0, 0, &object([-1.0, 0.0, 0.0], 0)).unwrap();
            r.push(0, 1, &object([-1.0, -1.0, 0.0], 2)).unwrap();
            let out = run(&mut r, &[1.0; 4]);
            let side = target.index("Ls").unwrap();
            let gains: Vec<f32> = out
                .chunks_exact(target.channels())
                .map(|f| f[side])
                .collect();
            let k = db(trim);
            assert!(near(&gains, &[k, k, 2.0 * H * k, k]), "{name}: {gains:?}");
            let top = if name == "5.1.2" { "Ltm" } else { "Ltf" };
            let at = target.speakers[target.index(top).unwrap()]
                .position
                .map(|v| v as f32);
            let gains = object_gains(name, options.small, at);
            let mut want = vec![0.0; target.channels()];
            want[target.index(top).unwrap()] = 1.0;
            assert!(near(&gains, &want), "{name}: {gains:?}");
        }
    }

    /// 5.1.2 and 5.1.4 of `normal` pan the ear level as the 5.1 of `normal`
    /// does, the surrounds at the back, at every height; the top
    /// loudspeakers are those of the other modes, which keep the surrounds at
    /// the side, and so does a render that follows no mode.
    #[test]
    fn the_surrounds_of_5_1_2_and_5_1_4_under_normal() {
        use WarpMode::{Normal, Warping};
        for name in ["5.1.2", "5.1.4"] {
            let g = |mode, p| object_gains(name, SmallLayout::Downmix(mode), p);
            let tops = layout(name).unwrap().channels() - 6;
            let ear = |ls: f64, l: f64| {
                let mut v = vec![l, 0.0, 0.0, 0.0, ls, 0.0];
                v.resize(6 + tops, 0.0);
                v
            };
            // halfway along the side: between L and Ls, where the side target
            // has all of it on Ls; at the back wall both agree
            assert!(near(&g(Normal, [-1.0, 0.0, 0.0]), &ear(H, H)), "{name}");
            assert!(near(&g(Warping, [-1.0, 0.0, 0.0]), &ear(1.0, 0.0)));
            assert!(near(&g(Normal, [-1.0, -1.0, 0.0]), &ear(1.0, 0.0)));
            for p in [
                [-1.0, 0.0, 0.0],
                [0.3, -0.5, 0.4],
                [-0.7, 0.6, 0.8],
                [0.2, -0.2, 1.0],
            ] {
                let (n, w) = (g(Normal, p), g(Warping, p));
                assert_eq!(n[6..], w[6..], "{name} {p:?}: the top moved");
                // the ear level is the 5.1's at ear level, at the share the
                // height leaves it
                let share = (f64::from(p[2]) * std::f64::consts::FRAC_PI_2).cos();
                let five = object_gains("5.1", SmallLayout::Downmix(Normal), [p[0], p[1], 0.0]);
                let want: Vec<f64> = five.iter().map(|v| share * f64::from(*v)).collect();
                assert!(near(&n[..6], &want), "{name} {p:?}: {n:?} {want:?}");
                assert_eq!(
                    object_gains(name, SmallLayout::Direct, p),
                    w,
                    "{name} {p:?}"
                );
            }
        }
        // a layout with a back pair of its own has nothing to move
        for name in ["7.1", "7.1.2", "7.1.4", "9.1.6"] {
            for p in [[-1.0, 0.0, 0.0], [0.3, -0.5, 0.4]] {
                assert_eq!(
                    object_gains(name, SmallLayout::Downmix(Normal), p),
                    object_gains(name, SmallLayout::Downmix(Warping), p),
                    "{name} {p:?}"
                );
            }
        }
    }

    /// The bed channels of 5.1.2 and 5.1.4 stay where they are under
    /// `normal`: a side surround bed, an object at the side of the room, is
    /// whole on the surround, where an object there no longer is. So do the
    /// trims.
    #[test]
    fn normal_moves_no_bed_and_no_trim_of_5_1_2_and_5_1_4() {
        use WarpMode::{Normal, Warping};
        for name in ["5.1.2", "5.1.4"] {
            for (channel, how) in [
                (BedChannel::Ls, BedMode::Object),
                (BedChannel::Lb, BedMode::Object),
                (BedChannel::Tfl, BedMode::Object),
                (BedChannel::Ls, BedMode::SpeakerAnchored),
            ] {
                let of = |mode| {
                    let options = RenderOptions {
                        small: SmallLayout::Downmix(mode),
                        bed: how,
                        ..RenderOptions::default()
                    };
                    let to = layout(name).unwrap();
                    let kinds = [spec(Element::Bed(channel))];
                    let mut r = Renderer::with_options(to, &kinds, options).unwrap();
                    assert_eq!(r.layout_trim(), LayoutTrim::of(to), "{name}");
                    r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
                    run(&mut r, &[1.0])
                };
                assert_eq!(of(Normal), of(Warping), "{name} {channel:?} {how:?}");
            }
        }
    }

    /// 2.0 is the Lo/Ro of the 5.1: C and the surround at -3 dB; other
    /// layouts are rendered directly.
    #[test]
    fn stereo_is_the_lo_ro_of_the_5_1() {
        use WarpMode::{Normal, Warping};
        let a = 10f64.powf(-3.0 / 20.0);
        let g = |mode, p| object_gains("2.0", SmallLayout::Downmix(mode), p);
        assert!(near(&g(Normal, [-1.0, 0.0, 0.0]), &[H + a * H, 0.0]));
        assert!(near(&g(Warping, [-1.0, 0.0, 0.0]), &[a, 0.0]));
        assert!(near(&g(Warping, [0.0, 1.0, 0.0]), &[a, a]));
        assert!(near(&g(Normal, [1.0, 1.0, 0.0]), &[0.0, 1.0]));
        // the direct 2.0 render has one row: a back object plays at the front
        assert!(near(
            &object_gains("2.0", SmallLayout::Direct, [-1.0, -1.0, 0.0]),
            &[1.0, 0.0]
        ));
        assert!(near(
            &object_gains("7.1.4", SmallLayout::Downmix(Warping), [1.0, -0.5, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, 0.0, H, 0.0, H, 0.0, 0.0, 0.0, 0.0]
        ));
    }

    /// A renderer of the fold alone with the beds routed by table 6: the
    /// trims are off.
    fn with_table_6(layout_name: &str, small: SmallLayout, elements: &[ElementSpec]) -> Renderer {
        let mut r = Renderer::with_options(
            layout(layout_name).unwrap(),
            elements,
            RenderOptions {
                bed: BedMode::SpeakerAnchored,
                small,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        r.set_trims(Trims::Off, 0);
        r
    }

    /// Channels added behind the elements play at the places of their beds from
    /// the sample they are added at, and no event of the metadata moves them.
    #[test]
    fn added_channels_play_at_their_places_and_nothing_moves_them() {
        let elements = [spec(Element::Bed(BedChannel::LFE))];
        for (name, channels, expected) in [
            // the 5.1 is L R C LFE Ls Rs
            ("5.1", &[BedChannel::Ls][..], [0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            ("5.1", &[BedChannel::C], [0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
        ] {
            let small = SmallLayout::Downmix(WarpMode::Warping);
            let mut r = with_table_6(name, small, &elements);
            r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
            assert!(near(&run(&mut r, &[1.0]), &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
            r.add_channels(channels);
            assert_eq!(r.elements(), 2);
            assert!(near(&run(&mut r, &[0.0, 1.0]), &expected), "{channels:?}");
            r.push(0, r.position, &bed(Gain::MinusInfinity, 0)).unwrap();
            assert!(near(&run(&mut r, &[0.0, 1.0]), &expected), "{channels:?}");
        }
        // nor does the distribution of a bed that has the channel too
        let distributed = distribution_bed(175);
        assert!(distributed.channels.contains(&BedChannel::Ls));
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let mut r = Renderer::for_program(layout("7.1.4").unwrap(), &program).unwrap();
        r.add_channels(&[BedChannel::Ls]);
        let input = [0.0, 1.0].repeat(128);
        let before = run(&mut r, &input);
        r.set_bed_distribution(true, &[distributed], r.position);
        assert!(before.iter().any(|s| *s != 0.0));
        assert_eq!(run(&mut r, &input), before);
    }

    /// Nor have they the trims or the bed distribution of before, and what is
    /// set of them afterwards is for the elements that begin, not for those
    /// that end: an event and a held state of before are as they were.
    #[test]
    fn elements_that_begin_anew_have_the_settings_of_a_new_render() {
        let spread = distribution_bed(271);
        let program = Program {
            beds: vec![spread.channels.clone()],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let channel = spread.channels.iter().position(|&ch| ch == BedChannel::Ls);
        let (index, object_index) = (channel.unwrap(), spread.channels.len());
        // Ls by its row or both ways, and an object at the back
        for (name, trims) in [("7.1.2", false), ("5.1", true)] {
            let layout = layout(name).unwrap();
            let new = || Renderer::for_program(layout, &program).unwrap();
            let back = object([-1.0, -1.0, 0.0], 0);
            let play = |r: &mut Renderer, at: u64| {
                r.push(index, at, &bed(Gain::Db(0), 0)).unwrap();
                r.push(object_index, at, &back).unwrap();
                r.push(index, at + 8, &bed(Gain::Db(-6), 0)).unwrap();
            };
            let set = |r: &mut Renderer, at: u64| {
                r.set_bed_distribution(true, std::slice::from_ref(&spread), at);
                if trims {
                    r.set_trims(Trims::Off, at);
                }
            };
            // the programme of before, its settings and an event close to its end
            let play_before = |r: &mut Renderer, had: Option<u64>| {
                play(r, 0);
                if let Some(at) = had {
                    set(r, at);
                }
                r.push(index, 36, &bed(Gain::Db(0), 0)).unwrap();
            };
            let input = |frames: usize| {
                let mut row = vec![0.0; object_index + 1];
                (row[index], row[object_index]) = (1.0, 0.5);
                row.repeat(frames)
            };
            let outs = layout.channels();
            // the programme of before alone, and the new one alone, each with
            // the settings of its own or without; a switch at 4 is still on
            // its way where the new one begins
            for (had, own) in [None, Some(0), Some(4)]
                .into_iter()
                .flat_map(|had| [(had, false), (had, true)])
            {
                let mut before = new();
                play_before(&mut before, had);
                let before = run(&mut before, &input(40));
                // the settings after the first events, or ahead of them
                for first in [0, 4] {
                    let begin = |r: &mut Renderer, at: u64, settings: u64| {
                        if own && first > 0 {
                            set(r, settings);
                        }
                        play(r, at + first);
                        if own && first == 0 {
                            set(r, settings);
                        }
                    };
                    let mut alone = new();
                    begin(&mut alone, 0, 0);
                    let alone = run(&mut alone, &input(100));
                    if first == 0 {
                        let same = own == (had == Some(0));
                        assert_eq!(before[..outs] == alone[..outs], same, "{name} {had:?}");
                    }
                    let mut r = new();
                    play_before(&mut r, had);
                    let mut out = run(&mut r, &input(20));
                    r.push(index, 60, &bed(Gain::Db(0), 0)).unwrap();
                    r.begin_anew(40);
                    assert_eq!(*r.trims(), Trims::default());
                    // from ahead of the first place, as a payload has them
                    begin(&mut r, 40, 30);
                    out.extend(run(&mut r, &input(120)));
                    assert_eq!(out[..40 * outs], before, "{name} {had:?} {own} {first}");
                    assert_eq!(out[40 * outs..], alone, "{name} {had:?} {own} {first}");
                }
            }
        }
    }

    /// Elements that begin anew have nothing of where they were: not the
    /// place, not what was still to come, not the way from there. The channels
    /// added play on.
    #[test]
    fn elements_that_begin_anew_are_where_their_next_event_has_them() {
        let elements = [
            (Element::Object, 10),
            (Element::Bed(BedChannel::C), 2),
            (Element::Bed(BedChannel::LFE), 3),
        ]
        .map(|(kind, id)| ElementSpec { id: Some(id), kind });
        let (left, right) = ([-1.0, 1.0, 0.0], [1.0, 1.0, 0.0]);
        for ramp in [RampMode::Gain, RampMode::Position] {
            let options = RenderOptions {
                ramp,
                ..RenderOptions::default()
            };
            let layout = layout("5.1").unwrap();
            let mut r = Renderer::with_options(layout, &elements, options)
                .unwrap()
                .with_initial_ramp();
            r.push(0, 0, &object(left, 0)).unwrap();
            r.push(1, 0, &bed(Gain::Db(0), 0)).unwrap();
            r.push(2, 0, &bed(Gain::Db(0), 0)).unwrap();
            // the metadata of before reaches past the place
            r.push(0, 14, &object(left, 0)).unwrap();
            r.add_channels(&[BedChannel::Ls]);
            r.begin_anew(8);
            r.push(0, 12, &object(right, 4)).unwrap();
            r.push(0, 20, &object(left, 4)).unwrap();
            let out = run(&mut r, &[1.0; 4 * 32]);
            let rows: Vec<&[f32]> = out.as_chunks::<6>().0.iter().map(|row| &row[..]).collect();
            let is = |rows: &[&[f32]], l: f32, r: f32, beds: f32| {
                let expected = [l, r, beds, beds, 1.0, 0.0];
                rows.iter().all(|row| near(row, &expected.map(f64::from)))
            };
            assert!(is(&rows[..8], 1.0, 0.0, 1.0), "{:?}", &rows[..8]);
            assert!(is(&rows[8..12], 0.0, 0.0, 0.0), "{:?}", &rows[8..12]);
            assert!(is(&rows[12..=20], 0.0, 1.0, 0.0), "{:?}", &rows[12..=20]);
            // from there on it is on its way as ever
            assert!(rows[22][0] < 0.9 && rows[22][1] < 0.9, "{:?}", rows[22]);
            assert!(is(&rows[24..], 1.0, 0.0, 0.0), "{:?}", &rows[24..]);
        }
    }

    /// Under the table 6 reading, beds go by table 6 of the 5.1, unwarped,
    /// whatever the downmix; the 2.0 is its Lo/Ro, and the LFE leaves 2.0.
    /// g is m with both back channels in the bed, 1 without them.
    #[test]
    fn beds_go_by_table_6_of_the_51() {
        let a = 10f64.powf(-3.0 / 20.0);
        let elements = [
            spec(Element::Bed(BedChannel::Lb)),
            spec(Element::Bed(BedChannel::LFE)),
            spec(Element::Bed(BedChannel::Ls)),
        ];
        let with_small = with_table_6;
        let mut r = with_small("2.0", SmallLayout::Downmix(WarpMode::Warping), &elements);
        for i in 0..3 {
            r.push(i, 0, &bed(Gain::Db(0), 0)).unwrap();
        }
        assert!(near(&run(&mut r, &[1.0, 0.0, 0.0]), &[a * H, 0.0]));
        assert!(near(&run(&mut r, &[0.0, 1.0, 0.0]), &[0.0, 0.0]));
        assert!(near(&run(&mut r, &[0.0, 0.0, 1.0]), &[a, 0.0]));
        for mode in [WarpMode::Warping, WarpMode::LoRo, WarpMode::ProLogicIIx] {
            let mut r = with_small("5.1", SmallLayout::Downmix(mode), &elements);
            r.push(2, 0, &bed(Gain::Db(0), 0)).unwrap();
            assert!(near(
                &run(&mut r, &[0.0, 0.0, 1.0]),
                &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]
            ));
            // the back channel by the 5.1's column, not through the 7.1 a
            // Lo/Ro or Pro Logic IIx downmix folds from
            let mut r = with_small("5.1", SmallLayout::Downmix(mode), &elements);
            r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
            assert!(near(
                &run(&mut r, &[1.0, 0.0, 0.0]),
                &[0.0, 0.0, 0.0, 0.0, H, 0.0]
            ));
        }
        let pair = [
            spec(Element::Bed(BedChannel::Ls)),
            spec(Element::Bed(BedChannel::Lb)),
            spec(Element::Bed(BedChannel::Rb)),
        ];
        let mut r = with_small("5.1", SmallLayout::Downmix(WarpMode::Warping), &pair);
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        assert!(near(
            &run(&mut r, &[1.0, 0.0, 0.0]),
            &[0.0, 0.0, 0.0, 0.0, H, 0.0]
        ));
    }

    /// Elements on one loudspeaker add up, held or ramping (BS.2127-1
    /// clause 7.1: the outputs of the items are mixed together).
    #[test]
    fn elements_on_one_loudspeaker_add_up() {
        let elements = [
            spec(Element::Bed(BedChannel::LFE)),
            spec(Element::Bed(BedChannel::LFE2)),
            spec(Element::Object),
            spec(Element::Object),
        ];
        let mut r = Renderer::new(layout("5.1").unwrap(), &elements).unwrap();
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        r.push(1, 0, &bed(Gain::Db(0), 0)).unwrap();
        r.push(2, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(3, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(3, 2, &object([1.0, 1.0, 0.0], 4)).unwrap();
        let out = run(&mut r, &[1.0, 2.0, 4.0, 8.0].repeat(4));
        let frame = |i: usize| &out[6 * i..6 * i + 6];
        assert_eq!(frame(0), [12.0, 0.0, 0.0, 3.0, 0.0, 0.0]);
        assert_eq!(frame(2), [12.0, 0.0, 0.0, 3.0, 0.0, 0.0]);
        assert_eq!(frame(3), [10.0, 2.0, 0.0, 3.0, 0.0, 0.0]);
    }

    /// An object's gain and activity scale it, held and ramping, and a bed
    /// ramps its gain too.
    #[test]
    fn object_gain_and_activity_ramp() {
        let g6 = 10f64.powf(-6.0 / 20.0);
        let mut r = one_object("2.0");
        let left = [-1.0, 1.0, 0.0];
        r.push(0, 0, &object_with(left, 0, Gain::Db(-6), true))
            .unwrap();
        r.push(0, 1, &object_with(left, 0, Gain::Db(0), false))
            .unwrap();
        r.push(0, 2, &object_with(left, 0, Gain::MinusInfinity, true))
            .unwrap();
        r.push(0, 3, &object_with(left, 4, Gain::Db(0), true))
            .unwrap();
        r.push(0, 8, &object_with(left, 2, Gain::Db(0), false))
            .unwrap();
        let out = run(&mut r, &[1.0; 12]);
        let l: Vec<f32> = out.iter().step_by(2).copied().collect();
        assert!(near(
            &l,
            &[g6, 0.0, 0.0, 0.0, 0.25, 0.5, 0.75, 1.0, 1.0, 0.5, 0.0, 0.0]
        ));
        assert!(out.iter().skip(1).step_by(2).all(|v| *v == 0.0));
        let mut r =
            Renderer::new(layout("2.0").unwrap(), &[spec(Element::Bed(BedChannel::L))]).unwrap();
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        r.push(0, 1, &bed(Gain::MinusInfinity, 4)).unwrap();
        let out = run(&mut r, &[1.0; 6]);
        let l: Vec<f32> = out.iter().step_by(2).copied().collect();
        assert_eq!(l, [1.0, 1.0, 0.75, 0.5, 0.25, 0.0]);
    }

    /// Events take effect in the order of their samples whatever order they
    /// are pushed in; those for one sample in the order pushed.
    #[test]
    fn events_pushed_out_of_order_take_effect_in_time() {
        let mut r = one_object("2.0");
        r.push(0, 6, &object([1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 2, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 4, &object([0.0, 1.0, 0.0], 0)).unwrap();
        r.push(0, 4, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        let out = run(&mut r, &[1.0; 8]);
        assert_eq!(r.late_events(), 0);
        assert_eq!(
            out,
            [
                0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0
            ]
        );
    }

    /// Two elements with one id are refused: an event could reach only one.
    #[test]
    fn a_repeated_id_is_refused() {
        let program = Program {
            beds: vec![vec![BedChannel::L, BedChannel::R], vec![BedChannel::L]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        assert_eq!(
            Renderer::for_program(layout("2.0").unwrap(), &program).err(),
            Some(RenderError::RepeatedId(0))
        );
        let one = ElementSpec {
            id: Some(10),
            kind: Element::Object,
        };
        assert_eq!(
            Renderer::new(layout("2.0").unwrap(), &[one, one]).err(),
            Some(RenderError::RepeatedId(10))
        );
    }

    /// The output is overwritten, not added to, and no frames is no work.
    #[test]
    fn the_output_is_overwritten() {
        let mut r = one_object("2.0");
        r.push(0, 0, &object([-1.0, 1.0, 0.0], 0)).unwrap();
        let mut out = [5.0f32; 4];
        r.render(&[1.0, 1.0], &mut out);
        assert_eq!(out, [1.0, 0.0, 1.0, 0.0]);
        r.render(&[], &mut []);
        assert_eq!(r.position(), 2);
    }

    /// A position that is not a finite number is refused: it would be
    /// rendered at a corner of the room.
    #[test]
    fn a_position_that_is_not_a_number_is_refused() {
        let mut r = one_object("7.1.4");
        for pos in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, f32::NEG_INFINITY],
        ] {
            assert_eq!(
                r.push(0, 0, &object(pos, 0)),
                Err(RenderError::NotFinitePosition(0))
            );
        }
        let event = Event {
            id: 10,
            sample_pos: 0,
            state: object([f32::NAN; 3], 0),
            previous: None,
        };
        assert_eq!(r.push_event(&event), Err(RenderError::NotFinitePosition(0)));
        assert_eq!(run(&mut r, &[1.0]), vec![0.0; 12], "nothing was queued");
    }

    /// With no elements there is nothing to take input of.
    #[test]
    #[should_panic(expected = "no input of no elements")]
    fn no_elements_take_no_input() {
        let mut r = Renderer::new(layout("2.0").unwrap(), &[]).unwrap();
        r.render(&[], &mut [0.0; 4]);
        assert_eq!(r.position(), 2);
        r.render(&[1.0], &mut [0.0; 2]);
    }

    /// The renderer takes the bed mode it is given: table 16 folds a side
    /// bed of 2.0 into its front loudspeaker at -3 dB.
    #[test]
    fn the_bed_mode_reaches_the_renderer() {
        let mut r = Renderer::with_options(
            layout("2.0").unwrap(),
            &[spec(Element::Bed(BedChannel::Rs))],
            RenderOptions {
                bed: BedMode::MappingRules,
                small: SmallLayout::Direct,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        // untrimmed: a bed channel is not
        assert!(near(&run(&mut r, &[1.0]), &[0.0, H]));
    }

    /// The automatic trim of 5.1: an object by its position before the
    /// warp, a bed channel rendered as an object by its nominal position,
    /// never the LFE; 7.1.4 has no automatic trim.
    #[test]
    fn elements_are_trimmed_where_they_are() {
        let elements = [
            spec(Element::Object),
            spec(Element::Bed(BedChannel::Tfl)),
            spec(Element::Bed(BedChannel::LFE)),
        ];
        let mut r =
            Renderer::with_options(layout("5.1").unwrap(), &elements, RenderOptions::default())
                .unwrap();
        assert_eq!(r.trims(), &Trims::Automatic);
        assert_eq!(r.layout_trim().configuration, 1);
        // y = 0.5 is Y = 0.25 before the warp: 0.25/0.6 of -3 dB; the warp
        // takes it to y = 0, half way between L and Ls
        r.push(0, 0, &object([-1.0, 0.5, 0.0], 0)).unwrap();
        for i in 1..3 {
            r.push(i, 0, &bed(Gain::Db(0), 0)).unwrap();
        }
        let t = db(-3.0 * 0.25 / 0.6);
        assert!(near(
            &run(&mut r, &[1.0, 0.0, 0.0]),
            &[H * t, 0.0, 0.0, 0.0, H * t, 0.0]
        ));
        // the top front bed to the front left, trimmed as at the ceiling
        assert!(near(
            &run(&mut r, &[0.0, 1.0, 0.0]),
            &[db(-3.0), 0.0, 0.0, 0.0, 0.0, 0.0]
        ));
        assert!(near(
            &run(&mut r, &[0.0, 0.0, 1.0]),
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        ));
        let mut r = one_object("7.1.4");
        assert_eq!(r.layout_trim().configuration, 8);
        r.push(0, 0, &object([-1.0, -1.0, 0.0], 0)).unwrap();
        assert_eq!(run(&mut r, &[1.0])[4], 1.0);
    }

    /// The 2.0 of a downmix is trimmed as its 5.1, a 2.0 panned directly as
    /// itself (configuration 0, -4.5 dB).
    #[test]
    fn a_stereo_is_trimmed_as_what_it_is_made_from() {
        let elements = [spec(Element::Object)];
        let folded = Renderer::new(layout("2.0").unwrap(), &elements).unwrap();
        assert_eq!(folded.layout_trim(), LayoutTrim::of(layout("5.1").unwrap()));
        assert_eq!(folded.layout_trim().configuration, 1);
        let direct = Renderer::with_options(
            layout("2.0").unwrap(),
            &elements,
            RenderOptions {
                small: SmallLayout::Direct,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        assert_eq!(direct.layout_trim().configuration, 0);
        assert_eq!(direct.layout_trim().max_db, -4.5);
    }

    /// A ramp of the position starts at ear level too, not below it.
    #[test]
    fn a_position_ramp_from_below_ear_level_starts_at_ear_level() {
        let go = |z: f32| {
            let mut r = Renderer::with_options(
                layout("7.1.4").unwrap(),
                &[spec(Element::Object)],
                RenderOptions {
                    ramp: RampMode::Position,
                    ..RenderOptions::default()
                },
            )
            .unwrap();
            r.push(0, 0, &object([-1.0, 1.0, z], 0)).unwrap();
            r.push(0, 1, &object([-1.0, 1.0, 1.0], 4)).unwrap();
            run(&mut r, &[1.0; 6])
        };
        assert_eq!(go(-1.0), go(0.0));
    }

    /// The panner and the trim both put an object below ear level at ear
    /// level: at the front no trim, at the back the surround share alone.
    #[test]
    fn an_object_below_ear_level_is_rendered_at_ear_level() {
        for (x, y) in [(-1.0, 1.0), (0.3, 0.2), (1.0, -1.0)] {
            let at = |z: f32| {
                let mut r = one_object("5.1");
                r.push(0, 0, &object([x, y, z], 0)).unwrap();
                run(&mut r, &[1.0])
            };
            assert_eq!(at(-1.0), at(0.0), "{x} {y}");
            assert_eq!(at(-0.3), at(0.0), "{x} {y}");
        }
    }

    /// Bed channels follow table 6 where a point at their position would
    /// not: the wide channel to the front alone at -3 dB, the top side
    /// between the top front and top back of 7.1.4, the top front of 7.1
    /// into its side surround at -3 dB.
    #[test]
    fn beds_go_by_table_6() {
        let elements = [
            spec(Element::Bed(BedChannel::Lw)),
            spec(Element::Bed(BedChannel::Tsr)),
            spec(Element::Bed(BedChannel::Tfl)),
        ];
        for (name, input, routes, table) in [
            ("7.1.4", [1.0, 0.0, 0.0], &[("L", H)][..], true),
            (
                "7.1.4",
                [0.0, 1.0, 0.0],
                &[("Rtf", H), ("Rtb", H)][..],
                true,
            ),
            ("7.1", [0.0, 0.0, 1.0], &[("Lss", H)][..], true),
            ("7.1", [0.0, 0.0, 1.0], &[("L", 1.0)][..], false),
        ] {
            let l = layout(name).unwrap();
            let mut r = if table {
                with_table_6(name, SmallLayout::default(), &elements)
            } else {
                with_small(name, SmallLayout::default(), &elements)
            };
            for i in 0..3 {
                r.push(i, 0, &bed(Gain::Db(0), 0)).unwrap();
            }
            let mut want = vec![0.0; l.channels()];
            for &(speaker, g) in routes {
                want[l.index(speaker).unwrap()] = g;
            }
            assert!(near(&run(&mut r, &input), &want), "{name} {input:?}");
        }
        // a 2.0 panned directly: the centre to both at -3 dB, as an object
        // at its place and by the table
        let centre = [spec(Element::Bed(BedChannel::C))];
        for mut r in [
            with_small("2.0", SmallLayout::Direct, &centre),
            with_table_6("2.0", SmallLayout::Direct, &centre),
        ] {
            r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
            assert!(near(&run(&mut r, &[1.0]), &[H, H]));
        }
    }

    /// The trims a programme gives take effect at their sample for every
    /// object: one without an event there (off at 1, then its own surround
    /// trim of the 5.1's configuration at 2), and an event at or after it
    /// that was pushed before them.
    #[test]
    fn the_trims_of_a_programme_reach_every_object_at_their_sample() {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let mut r = Renderer::new(
            layout("5.1").unwrap(),
            &[spec(Element::Object), spec(Element::Object)],
        )
        .unwrap();
        let back = [0.0, -1.0, 0.0];
        let front = [0.0, 1.0, 0.0];
        r.push(0, 0, &object(back, 0)).unwrap();
        r.push(1, 0, &object(front, 0)).unwrap();
        r.push(1, 2, &object(back, 0)).unwrap();
        r.set_trims(Trims::Off, 1);
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[1].surround_db = Some(-6.0);
        r.set_trims(Trims::PerConfiguration(Box::new(configs)), 2);
        let one = run(&mut r, &[1.0, 0.0].repeat(3));
        let other = run(&mut r, &[0.0, 1.0]);
        let surround = |g: f64| [0.0, 0.0, 0.0, 0.0, H * g, H * g];
        assert!(near(&one[..6], &surround(db(-3.0))), "{one:?}");
        assert!(near(&one[6..12], &surround(1.0)), "{one:?}");
        assert!(near(&one[12..], &surround(db(-6.0))), "{one:?}");
        // the event of object 1 at 2 was pushed under the automatic trim
        assert!(near(&other, &surround(db(-6.0))), "{other:?}");
    }

    /// An object without an event moves to its new trim over the ramp of its
    /// state, from where it is.
    #[test]
    fn a_change_of_trims_ramps_as_the_object_does() {
        let mut r = one_object("5.1");
        r.push(0, 0, &object([0.0, -1.0, 0.0], 2)).unwrap();
        r.set_trims(Trims::Off, 2);
        let out = run(&mut r, &[1.0; 5]);
        let at = |i: usize| f64::from(out[6 * i + 4]) / H;
        let t = db(-3.0);
        assert!(
            (at(1) - t).abs() < 1e-6 && (at(2) - t).abs() < 1e-6,
            "{out:?}"
        );
        assert!((at(3) - (t + 1.0) / 2.0).abs() < 1e-6, "{out:?}");
        assert!((at(4) - 1.0).abs() < 1e-6, "{out:?}");
    }

    /// In the position reading of a ramp the trim goes with the gain factor.
    #[test]
    fn a_position_ramp_carries_the_trim() {
        let options = RenderOptions {
            ramp: RampMode::Position,
            ..RenderOptions::default()
        };
        let ramp = |trims: Trims| {
            let mut r =
                Renderer::with_options(layout("5.1").unwrap(), &[spec(Element::Object)], options)
                    .unwrap();
            r.set_trims(trims, 0);
            r.push(0, 0, &object([0.0, 1.0, 0.0], 0)).unwrap();
            r.push(0, 1, &object([0.0, -1.0, 0.0], 2)).unwrap();
            run(&mut r, &[1.0; 4])
        };
        let out = ramp(Trims::Automatic);
        assert!(near(&out[..6], &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]));
        let end = H * db(-3.0);
        assert!(near(&out[18..], &[0.0, 0.0, 0.0, 0.0, end, end]), "{out:?}");
        // halfway the factor is halfway between the untrimmed start and the
        // trimmed end, where the position is
        let untrimmed = ramp(Trims::Off);
        let k = (1.0 + db(-3.0)) / 2.0;
        let half: Vec<f64> = untrimmed[12..18]
            .iter()
            .map(|&g| f64::from(g) * k)
            .collect();
        assert!(half.iter().any(|&g| g > 0.1), "{untrimmed:?}");
        assert!(near(&out[12..18], &half), "{out:?} {untrimmed:?}");
    }

    /// The level of each loudspeaker of `layout_name` for bed channel
    /// `channel` alone, in dB (−200 for silence), with `trims` and the warp
    /// mode `mode` for 5.1 and 2.0.
    fn bed_levels(
        layout_name: &str,
        channel: BedChannel,
        trims: &Trims,
        mode: WarpMode,
    ) -> Vec<f64> {
        let mut r = Renderer::with_options(
            layout(layout_name).unwrap(),
            &[spec(Element::Bed(channel))],
            RenderOptions {
                small: SmallLayout::Downmix(mode),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        r.set_trims(trims.clone(), 0);
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        run(&mut r, &[1.0])
            .iter()
            .map(|&g| 20.0 * f64::from(g.abs()).max(1e-10).log10())
            .collect()
    }

    /// Bed channels as Dolby's consumer renderer was measured to render
    /// them (round 11, package P2: a bed of twelve channels encoded to
    /// E-AC-3 JOC by Dolby's encoder, its warp mode normal, the automatic
    /// trim; each channel's level on each loudspeaker against the channel
    /// Dolby's decoder gave, to 0.01 dB; package P2b found the same within
    /// 0.006 dB on another master): each to one loudspeaker, that of an
    /// object at its nominal position under room balance, at the automatic
    /// trim of that position. The right-hand channels mirror these.
    #[test]
    fn beds_are_rendered_as_dolby_was_measured_to() {
        use BedChannel::{C, L, Lb, Ls, Tbl, Tfl};
        /// The loudspeakers a channel sounds on, and at what level in dB.
        type Shares = &'static [(&'static str, f64)];
        let measured: [(&str, BedChannel, Shares); 31] = [
            ("5.1", L, &[("L", 0.0)]),
            ("5.1", C, &[("C", 0.0)]),
            ("5.1", Ls, &[("Ls", -2.50)]),
            ("5.1", Lb, &[("Ls", -3.00)]),
            ("5.1", Tfl, &[("L", -3.00)]),
            ("5.1", Tbl, &[("Ls", -3.00)]),
            ("7.1", Ls, &[("Lss", -1.24)]),
            ("7.1", Lb, &[("Lrs", -1.49)]),
            ("7.1", Tfl, &[("L", -1.49)]),
            ("7.1", Tbl, &[("Lrs", -1.49)]),
            ("5.1.2", Ls, &[("Ls", -1.87)]),
            ("5.1.2", Lb, &[("Ls", -2.25)]),
            ("5.1.2", Tfl, &[("Ltm", -2.25)]),
            ("5.1.2", Tbl, &[("Ltm", -2.25)]),
            ("7.1.2", Ls, &[("Lss", -0.62)]),
            ("7.1.2", Lb, &[("Lrs", -0.75)]),
            ("7.1.2", Tfl, &[("Ltm", -0.75)]),
            ("7.1.2", Tbl, &[("Ltm", -0.75)]),
            ("5.1.4", Ls, &[("Ls", -1.24)]),
            ("5.1.4", Lb, &[("Ls", -1.49)]),
            ("5.1.4", Tfl, &[("Ltf", -1.49)]),
            ("5.1.4", Tbl, &[("Ltb", -1.49)]),
            ("7.1.4", Ls, &[("Lss", 0.0)]),
            ("7.1.4", Lb, &[("Lrs", 0.0)]),
            ("7.1.4", Tfl, &[("Ltf", 0.0)]),
            ("7.1.4", Tbl, &[("Ltb", 0.0)]),
            ("2.0", L, &[("L", 0.0)]),
            ("2.0", C, &[("L", -3.00), ("R", -3.00)]),
            ("2.0", Ls, &[("L", -5.50)]),
            ("2.0", Lb, &[("L", -6.00)]),
            ("2.0", Tbl, &[("L", -6.00)]),
        ];
        for (name, channel, want) in measured {
            let l = layout(name).unwrap();
            let got = bed_levels(name, channel, &Trims::Automatic, WarpMode::Normal);
            for (k, speaker) in l.speakers.iter().enumerate() {
                match want.iter().find(|(s, _)| *s == speaker.name) {
                    Some((_, db)) => {
                        assert!((got[k] - db).abs() < 0.02, "{name} {channel:?}: {got:?}");
                    }
                    None => assert!(got[k] < -100.0, "{name} {channel:?}: {got:?}"),
                }
            }
        }
    }

    /// A programme's own trims reach a bed channel rendered as an object as
    /// they reach an object (package P2b: surround −6 dB and height −9 dB in
    /// configuration 1, on 5.1 and its 2.0; Dolby's render, to 0.01 dB), and
    /// a change of them takes effect at its sample.
    #[test]
    fn a_programmes_trims_reach_the_beds() {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[1].surround_db = Some(-6.0);
        configs[1].height_db = Some(-9.0);
        let own = Trims::PerConfiguration(Box::new(configs));
        for (name, channel, speaker, dolby) in [
            ("5.1", BedChannel::Ls, "Ls", -6.00),
            ("5.1", BedChannel::Lb, "Ls", -6.00),
            ("5.1", BedChannel::Tfl, "L", -9.00),
            ("5.1", BedChannel::Tbl, "Ls", -9.00),
            ("2.0", BedChannel::Tbl, "L", -12.00),
        ] {
            let l = layout(name).unwrap();
            let got = bed_levels(name, channel, &own, WarpMode::Normal);
            let k = l.index(speaker).unwrap();
            assert!((got[k] - dolby).abs() < 0.01, "{name} {channel:?}: {got:?}");
        }
        // the trims change under a bed channel without an event of its own
        let mut r = Renderer::new(
            layout("5.1").unwrap(),
            &[spec(Element::Bed(BedChannel::Lb))],
        )
        .unwrap();
        r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        r.set_trims(Trims::Off, 1);
        let out = run(&mut r, &[1.0; 2]);
        assert!(near(
            &out,
            &[
                0.0,
                0.0,
                0.0,
                0.0,
                db(-3.0),
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0
            ]
        ));
    }

    #[test]
    fn wide_and_middle_top_beds_follow_the_effective_warp_mode() {
        use BedChannel::{Ls, Lw, Rw, Tsl, Tsr};
        use WarpMode::{LoRo, Normal, ProLogicIIx, Warping};
        for (name, mode, channel, expected) in [
            ("5.1", Normal, Lw, &[("L", 0.96808), ("Ls", 0.25065)][..]),
            ("5.1", Normal, Rw, &[("R", 0.96808), ("Rs", 0.25065)]),
            ("5.1", Normal, Tsl, &[("L", 0.70709), ("Ls", 0.70712)]),
            ("5.1", Normal, Tsr, &[("R", 0.70709), ("Rs", 0.70712)]),
            ("5.1", LoRo, Tsl, &[("Ls", 1.0)]),
            ("5.1", ProLogicIIx, Tsl, &[("Ls", 1.0)]),
            ("5.1", ProLogicIIx, Rw, &[("R", 0.87435), ("Rs", 0.48530)]),
            ("5.1.2", ProLogicIIx, Lw, &[("L", 0.87435), ("Ls", 0.48530)]),
            ("5.1.4", ProLogicIIx, Tsl, &[("Ltf", H), ("Ltb", H)]),
            ("5.1", Warping, Tsr, &[("Rs", 1.0)]),
            ("5.1.2", Normal, Rw, &[("R", 0.96808), ("Rs", 0.25065)]),
            ("5.1.2", Normal, Tsr, &[("Rtm", 1.0)]),
            ("5.1.2", LoRo, Lw, &[("L", 0.87435), ("Ls", 0.48530)]),
            ("5.1.4", Normal, Lw, &[("L", 0.96808), ("Ls", 0.25065)]),
            ("5.1.4", Normal, Tsl, &[("Ltf", H), ("Ltb", H)]),
            ("5.1.4", Warping, Rw, &[("R", 0.87435), ("Rs", 0.48530)]),
            ("7.1.4", Normal, Lw, &[("L", 0.87435), ("Lss", 0.48530)]),
            ("7.1.4", Warping, Lw, &[("L", 0.87435), ("Lss", 0.48530)]),
            ("2.0", Normal, Tsl, &[("L", H * (1.0 + db(-3.0)))]),
            ("2.0", Warping, Tsr, &[("R", db(-3.0))]),
            ("5.1", Normal, Ls, &[("Ls", 1.0)]),
        ] {
            let got = bed_levels(name, channel, &Trims::Off, mode);
            for (speaker, gain_db) in layout(name).unwrap().speakers.iter().zip(got) {
                if let Some((_, gain)) = expected.iter().find(|(label, _)| *label == speaker.name) {
                    assert!(
                        (gain_db - 20.0 * gain.log10()).abs() <= 0.01,
                        "{name} {mode:?} {channel:?} {}: {gain_db}",
                        speaker.name
                    );
                } else {
                    assert!(gain_db <= -100.0, "{name} {mode:?} {channel:?} {speaker:?}");
                }
            }
        }
        for (channel, speaker, trim_db) in [(Lw, "L", -3.0 * (5.0 / 31.0) / 0.6), (Tsl, "Ls", -3.0)]
        {
            let i = layout("5.1").unwrap().index(speaker).unwrap();
            let dry = bed_levels("5.1", channel, &Trims::Off, Normal)[i];
            let auto = bed_levels("5.1", channel, &Trims::Automatic, Normal)[i];
            assert!((auto - dry - trim_db).abs() < 1e-5, "{channel:?}");
        }
    }

    #[test]
    fn wide_and_middle_top_beds_keep_table_6_in_direct() {
        for name in ["2.0", "5.1", "5.1.2", "5.1.4", "7.1", "7.1.2", "7.1.4"] {
            let target = layout(name).unwrap();
            let small = SmallLayout::Direct;
            let fold = fold_for(target, small);
            for channel in [
                BedChannel::Lw,
                BedChannel::Rw,
                BedChannel::Tsl,
                BedChannel::Tsr,
            ] {
                let gains = |mode| bed_row(target, fold.as_ref(), small, channel, mode, false);
                assert_eq!(gains(BedMode::Object), gains(BedMode::SpeakerAnchored));
            }
        }
    }

    #[test]
    fn wide_and_middle_top_beds_render_alongside_distributed_sides() {
        for (mask, channel, speaker, gain) in [
            (271, BedChannel::Lw, "Lss", 0.46344814),
            (79, BedChannel::Tsl, "Lss", 0.84194696),
        ] {
            let input_bed = distribution_bed(mask);
            let target = layout("7.1").unwrap();
            let elements: Vec<_> = input_bed
                .channels
                .iter()
                .map(|&ch| spec(Element::Bed(ch)))
                .collect();
            let mut renderer = Renderer::new(target, &elements).unwrap();
            renderer.set_bed_distribution(true, &[input_bed], 0);
            let mut plain = Renderer::new(target, &elements).unwrap();
            for (index, element) in elements.iter().enumerate() {
                if !matches!(element.kind, Element::Bed(ch) if ch == channel || ch == BedChannel::Ls)
                {
                    continue;
                }
                renderer
                    .push(index, renderer.position, &bed(Gain::Db(0), 0))
                    .unwrap();
                plain
                    .push(index, plain.position, &bed(Gain::Db(0), 0))
                    .unwrap();
                let mut input = vec![0.0; elements.len()];
                input[index] = 1.0;
                let distributed = run(&mut renderer, &input);
                let ordinary = run(&mut plain, &input);
                if element.kind == Element::Bed(BedChannel::Ls) {
                    let rear = target.index("Lrs").unwrap();
                    assert!(distributed[rear] > 0.40);
                    assert_eq!(ordinary[rear], 0.0);
                } else {
                    assert_eq!(distributed, ordinary);
                    let actual = f64::from(distributed[target.index(speaker).unwrap()]);
                    assert!((20.0 * (actual / gain).log10()).abs() <= 0.01);
                }
            }
        }
    }

    #[test]
    fn measured_bed_distribution_uses_the_inner_surround_row() {
        use BedChannel::Ls;
        use WarpMode::{LoRo, Normal, ProLogicIIx, Warping};
        let input = distribution_bed(15);
        let unmeasured = distribution_bed(27);
        let channels = [spec(Element::Bed(Ls))];
        for name in ["5.1", "2.0", "5.1.2", "5.1.4"] {
            let target = layout(name).unwrap();
            for mode in [Normal, Warping, LoRo, ProLogicIIx] {
                let render = |input: Option<&Bed>| {
                    let options = RenderOptions {
                        small: SmallLayout::Downmix(mode),
                        ..RenderOptions::default()
                    };
                    let mut r = Renderer::with_options(target, &channels, options).unwrap();
                    r.set_trims(Trims::Off, 0);
                    let notes = input.map_or(BedDistributionLoss::default(), |bed| {
                        r.set_bed_distribution(true, std::slice::from_ref(bed), 0)
                    });
                    r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
                    (run(&mut r, &[1.0]), notes)
                };
                let dry = render(None).0;
                let (distributed, notes) = render(Some(&input));
                let folded = matches!(mode, LoRo | ProLogicIIx);
                assert_eq!(notes, BedDistributionLoss::default(), "{name} {mode:?}");
                assert_eq!(
                    render(Some(&unmeasured)),
                    (
                        dry.clone(),
                        BedDistributionLoss {
                            unsupported_layout: false,
                            unmeasured: usize::from(folded),
                        },
                    ),
                    "{name} {mode:?}"
                );
                if !folded {
                    assert_eq!(distributed, dry, "{name} {mode:?}");
                    continue;
                }
                let (near_gain, far_gain) = if mode == LoRo {
                    (1.0, 0.0)
                } else {
                    (0.866_025_403_784_438_6, 0.5)
                };
                let rear = 0.473_123_044;
                let left = 0.880_996_406 + near_gain * rear;
                let right = far_gain * rear;
                let mut expected = vec![0.0; target.channels()];
                if name == "2.0" {
                    expected[0] = db(-3.0) * left;
                    expected[1] = db(-3.0) * right;
                } else {
                    expected[4] = left;
                    expected[5] = right;
                }
                assert!(
                    near(&distributed, &expected),
                    "{name} {mode:?}: {distributed:?}"
                );
            }
        }
    }

    /// Beds on 9.1.6 keep the untrimmed BS.2127-1 clause 8 path, and the LFE goes to the LFE.
    /// Under the Lo/Ro downmix the channels covered by the object rule
    /// still take the 5.1 of room balance.
    #[test]
    fn beds_outside_the_object_rule_keep_their_routing() {
        let a = Trims::Automatic;
        let normal = WarpMode::Normal;
        let nine = layout("9.1.6").unwrap();
        for ch in [
            BedChannel::Ls,
            BedChannel::Tbl,
            BedChannel::Lw,
            BedChannel::Rw,
            BedChannel::Tsl,
            BedChannel::Tsr,
        ] {
            assert!(!measured_as_object(nine, ch), "{ch:?}");
            let got = bed_levels("9.1.6", ch, &a, normal);
            let want = bed_gains(nine, ch);
            for (g, w) in got.iter().zip(&want) {
                assert!(
                    (g - 20.0 * w.max(1e-10).log10()).abs() < 1e-4,
                    "{ch:?} {got:?}"
                );
            }
        }
        // The stream's configuration 8 trims also reach the back bed of 7.1.4.
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[8].surround_db = Some(-6.0);
        let eight = Trims::PerConfiguration(Box::new(configs));
        let seven = layout("7.1.4").unwrap();
        let back = bed_levels("7.1.4", BedChannel::Lb, &eight, normal);
        assert!(
            (back[seven.index("Lrs").unwrap()] + 6.0).abs() < 1e-4,
            "{back:?}"
        );
        let lfe = bed_levels("5.1", BedChannel::LFE, &a, normal);
        assert!(lfe[3].abs() < 1e-6 && lfe.iter().filter(|g| **g > -100.0).count() == 1);
        // under the Lo/Ro downmix the measured channels still take the 5.1 of
        // room balance, trimmed
        let back = bed_levels("5.1", BedChannel::Lb, &a, WarpMode::LoRo);
        assert!((back[4] + 3.0).abs() < 1e-4 && back[5] < -100.0, "{back:?}");
    }

    #[test]
    fn speaker_anchored_916_beds_take_configuration_eight_trim_in_default_mode() {
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let nine = layout("9.1.6").unwrap();
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[8].surround_db = Some(-7.5);
        configs[8].height_db = Some(-4.5);
        let trims = Trims::PerConfiguration(Box::new(configs));
        for (channel, expected_db) in [
            (BedChannel::L, 0.0),
            (BedChannel::LFE, 0.0),
            (BedChannel::LFE2, 0.0),
            (BedChannel::Ls, -7.5),
            (BedChannel::Rb, -7.5),
            (BedChannel::Lw, -2.419_357_5),
            (BedChannel::Tfr, -4.5),
            (BedChannel::Tsl, -4.5),
            (BedChannel::Tbl, -4.5),
        ] {
            for mode in [BedMode::Object, BedMode::SpeakerAnchored] {
                let mut renderer = Renderer::with_options(
                    nine,
                    &[spec(Element::Bed(channel))],
                    RenderOptions {
                        bed: mode,
                        ..RenderOptions::default()
                    },
                )
                .unwrap();
                renderer.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
                let automatic = run(&mut renderer, &[1.0]);
                renderer.set_trims(trims.clone(), 1);
                let manual = run(&mut renderer, &[1.0]);
                let factor = if mode == BedMode::Object {
                    db(expected_db)
                } else {
                    1.0
                };
                for (flat, trimmed) in automatic.into_iter().zip(manual) {
                    assert!(
                        (f64::from(trimmed) - f64::from(flat) * factor).abs() < 1e-6,
                        "{channel:?} {mode:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_flat_916_bed_trim_does_not_restart_the_bed_gain_ramp() {
        let mut renderer = Renderer::new(
            layout("9.1.6").unwrap(),
            &[spec(Element::Bed(BedChannel::Ls))],
        )
        .unwrap();
        renderer.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
        run(&mut renderer, &[1.0]);
        renderer.push(0, 1, &bed(Gain::Db(-6), 8)).unwrap();
        run(&mut renderer, &[1.0; 3]);
        let mut reference = renderer.clone();
        renderer.set_trims(Trims::Off, 4);
        assert_eq!(
            run(&mut renderer, &[1.0; 8]),
            run(&mut reference, &[1.0; 8])
        );
    }

    /// The explicit speaker-anchored mode uses table 6, untrimmed, under the
    /// Pro Logic IIx downmix as well.
    #[test]
    fn speaker_anchored_pro_logic_iix_beds_keep_table_6() {
        use BedChannel::{C, L, LFE, Lb, Ls, R, Rb, Rs, Tbl, Tbr, Tfl, Tfr};
        let channels = [L, R, C, LFE, Ls, Rs, Lb, Rb, Tfl, Tfr, Tbl, Tbr];
        let elements: Vec<ElementSpec> =
            channels.iter().map(|&ch| spec(Element::Bed(ch))).collect();
        let n = elements.len();
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[1].surround_db = Some(-6.0);
        configs[1].height_db = Some(-9.0);
        configs[2].surround_db = Some(-4.0);
        let own = Trims::PerConfiguration(Box::new(configs));
        let render = |name: &str, mode: BedMode, trims: &Trims| {
            let mut r = Renderer::with_options(
                layout(name).unwrap(),
                &elements,
                RenderOptions {
                    bed: mode,
                    small: SmallLayout::Downmix(WarpMode::ProLogicIIx),
                    ..RenderOptions::default()
                },
            )
            .unwrap();
            r.set_trims(trims.clone(), 0);
            for i in 0..n {
                r.push(i, 0, &bed(Gain::Db(0), 0)).unwrap();
            }
            // one channel at a time
            let input: Vec<f32> = (0..n * n)
                .map(|k| if k / n == k % n { 1.0 } else { 0.0 })
                .collect();
            run(&mut r, &input)
        };
        for name in ["5.1", "2.0", "5.1.2", "5.1.4"] {
            let table = render(name, BedMode::SpeakerAnchored, &Trims::Off);
            assert_eq!(
                render(name, BedMode::SpeakerAnchored, &own),
                table,
                "{name}"
            );
            assert_ne!(render(name, BedMode::Object, &own), table, "{name}");
            if name == "5.1" {
                assert!((f64::from(table[4 * 6 + 4]) - H).abs() < 1e-7, "{table:?}");
            }
        }
    }

    #[test]
    fn pro_logic_iix_folds_bed_objects_and_trims_at_the_source() {
        use BedChannel::{Lb, Ls, Lw, Rb, Rs, Rw, Tbl, Tbr, Tfl, Tfr, Tsl, Tsr};
        use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig};
        let mode = WarpMode::ProLogicIIx;
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        for (i, cfg) in [1, 4, 7].into_iter().enumerate() {
            configs[cfg].surround_db = Some(-3.0 * (i + 1) as f32);
            configs[cfg].height_db = Some(-4.5 * (i + 1) as f32);
        }
        let own = Trims::PerConfiguration(Box::new(configs));
        for (name, source) in [
            ("5.1", "7.1"),
            ("2.0", "7.1"),
            ("5.1.2", "7.1.2"),
            ("5.1.4", "7.1.4"),
        ] {
            let trim_layout = layout(if name == "2.0" { "5.1" } else { name }).unwrap();
            for trim in [&Trims::Off, &Trims::Automatic, &own] {
                for ch in [Lb, Rb, Ls, Rs, Lw, Rw, Tfl, Tfr, Tbl, Tbr, Tsl, Tsr] {
                    let input: Vec<_> = bed_levels(source, ch, &Trims::Off, mode)
                        .into_iter()
                        .map(db)
                        .collect();
                    let near_gain = 0.866_025_403_784_438_6;
                    let left = input[6] + near_gain * input[4] + 0.5 * input[5];
                    let right = input[7] + near_gain * input[5] + 0.5 * input[4];
                    let mut expected = input[..4].to_vec();
                    expected.extend([left, right]);
                    expected.extend_from_slice(&input[8..]);
                    if name == "2.0" {
                        let share = db(-3.0);
                        expected = vec![
                            input[0] + share * (input[2] + left),
                            input[1] + share * (input[2] + right),
                        ];
                    }
                    let gain = db(LayoutTrim::of(trim_layout).db(trim, bed_position(ch)));
                    let actual = bed_levels(name, ch, trim, mode);
                    for (actual, expected) in actual.into_iter().zip(expected) {
                        assert!(
                            (db(actual) - gain * expected).abs() <= 2e-6,
                            "{name} {ch:?} {trim:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_panned_bed_modes_share_the_surround_fold() {
        for bed_mode in [BedMode::Cartesian, BedMode::MappingRules] {
            let options = RenderOptions {
                bed: bed_mode,
                small: SmallLayout::Downmix(WarpMode::ProLogicIIx),
                ..RenderOptions::default()
            };
            let mut r = Renderer::with_options(
                layout("5.1").unwrap(),
                &[spec(Element::Bed(BedChannel::Lb))],
                options,
            )
            .unwrap();
            r.push(0, 0, &bed(Gain::Db(0), 0)).unwrap();
            assert!(near(
                &run(&mut r, &[1.0]),
                &[0.0, 0.0, 0.0, 0.0, 3.0_f64.sqrt() / 2.0, 0.5]
            ));
        }
    }

    /// The bed modes that are not the default route to 5.1.2 and 5.1.4
    /// directly: the fold of the objects does not reach them.
    #[test]
    fn explicit_bed_modes_are_not_folded_on_height_layouts() {
        use BedChannel::{C, L, LFE, Lb, Ls, Lw, Tbl, Tfl, Tsl};
        for name in ["5.1.2", "5.1.4"] {
            let target = layout(name).unwrap();
            for warp in [WarpMode::LoRo, WarpMode::ProLogicIIx] {
                let small = SmallLayout::Downmix(warp);
                let fold = fold_for(target, small);
                assert!(fold.is_some());
                for mode in [
                    BedMode::SpeakerAnchored,
                    BedMode::Cartesian,
                    BedMode::MappingRules,
                ] {
                    for ch in [L, C, LFE, Ls, Lb, Lw, Tfl, Tbl, Tsl] {
                        assert_eq!(
                            bed_row(target, fold.as_ref(), small, ch, mode, true),
                            bed_row(target, None, small, ch, mode, true),
                            "{name} {warp:?} {mode:?} {ch:?}"
                        );
                    }
                }
            }
        }
    }
}
