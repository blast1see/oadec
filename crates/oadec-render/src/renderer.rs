//! The renderer: element audio and metadata events in, loudspeaker feeds out.
//!
//! Gains are computed once per metadata event (a block, in ITU-R BS.2127-1
//! terms) and the sample loop only scales and sums. Timing follows clauses 7.2
//! and 6.4.1 with an ETSI TS 103 420 update read as an ADM block whose
//! interpolation length is the update's `ramp_duration`:
//!
//! - the first event of an element takes effect at once (clause 7.2 case A);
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

use std::collections::{BTreeMap, VecDeque};

use oadec_emdf::oamd::{BedChannel, Gain};
use oadec_spatial::program::{ElementState, Event, FIRST_OBJECT_ID, Program, bed_channel_id};

use crate::direct::{BedMode, bed_gains_with};
use crate::layout::Layout;
use crate::point::PointPanner;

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

/// Choices where the documents allow more than one reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderOptions {
    /// How bed channels find their loudspeakers.
    pub bed: BedMode,
    /// What a ramp interpolates.
    pub ramp: RampMode,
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
}

/// A pending gain change.
#[derive(Debug, Clone)]
struct Change {
    at: u64,
    gains: Vec<f32>,
    ramp: u64,
    /// The object's position and gain factor, for [`RampMode::Position`].
    target: Option<([f64; 3], f64)>,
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
    /// Gains of a bed channel, computed once.
    bed: Vec<f64>,
    /// Position and gain factor at `start` and at `start + len`, when the
    /// ramp moves the position.
    from_target: Option<([f64; 3], f64)>,
    to_target: Option<([f64; 3], f64)>,
}

impl Slot {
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

    fn apply(&mut self, change: Change, now: u64) {
        let at = change.at.max(now);
        if self.started {
            let from: Vec<f32> = (0..self.to.len()).map(|c| self.gain_at(c, at)).collect();
            self.from_target = self.target_at(at);
            self.from = from;
            self.len = change.ramp;
        } else {
            self.from.clone_from(&change.gains);
            self.from_target = change.target;
            self.len = 0;
            self.started = true;
        }
        self.to_target = change.target;
        self.to = change.gains;
        self.start = at;
        self.ramp_outputs = (0..self.to.len())
            .filter(|&c| self.from[c] != 0.0 || self.to[c] != 0.0)
            .collect();
        self.fixed_outputs = (0..self.to.len())
            .filter(|&c| self.to[c] != 0.0)
            .map(|c| (c, self.to[c]))
            .collect();
    }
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
        Gain::Db(db) => 10f64.powf(f64::from(db) / 20.0),
        Gain::MinusInfinity => 0.0,
    }
}

/// Renders the elements of a programme to a loudspeaker layout.
#[derive(Debug, Clone)]
pub struct Renderer {
    layout: &'static Layout,
    slots: Vec<Slot>,
    ids: BTreeMap<u32, usize>,
    panner: PointPanner,
    /// Output index of each loudspeaker of the panner (the non-LFE outputs).
    panned: Vec<usize>,
    scratch: Vec<f64>,
    position: u64,
    late: u64,
    options: RenderOptions,
}

impl Renderer {
    /// A renderer of `elements` (in input order) to `layout`.
    #[must_use]
    pub fn new(layout: &'static Layout, elements: &[ElementSpec]) -> Self {
        Self::with_options(layout, elements, RenderOptions::default())
    }

    /// A renderer with the readings `options` chooses.
    #[must_use]
    pub fn with_options(
        layout: &'static Layout,
        elements: &[ElementSpec],
        options: RenderOptions,
    ) -> Self {
        let outputs = layout.channels();
        let (panned, positions): (Vec<usize>, Vec<[f64; 3]>) = layout
            .speakers
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.lfe)
            .map(|(i, s)| (i, s.position))
            .unzip();
        let slots = elements
            .iter()
            .map(|e| Slot {
                kind: e.kind,
                started: false,
                from: vec![0.0; outputs],
                to: vec![0.0; outputs],
                start: 0,
                len: 0,
                ramp_outputs: Vec::new(),
                fixed_outputs: Vec::new(),
                pending: VecDeque::new(),
                bed: match e.kind {
                    Element::Bed(ch) => bed_gains_with(layout, ch, options.bed),
                    _ => Vec::new(),
                },
                from_target: None,
                to_target: None,
            })
            .collect();
        let ids = elements
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.id.map(|id| (id, i)))
            .collect();
        let scratch = vec![0.0; positions.len()];
        Self {
            layout,
            slots,
            ids,
            panner: PointPanner::new(positions),
            panned,
            scratch,
            position: 0,
            late: 0,
            options,
        }
    }

    /// A renderer of the elements of `program` (see [`program_elements`]).
    #[must_use]
    pub fn for_program(layout: &'static Layout, program: &Program) -> Self {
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
                room_position(s.pos),
                if s.active { linear(s.gain) } else { 0.0 },
            )),
            _ => None,
        }
    }

    /// The output gains for an element of kind `kind` in state `state`.
    fn gains(&mut self, index: usize, state: &ElementState) -> Result<Vec<f32>, RenderError> {
        let outputs = self.layout.channels();
        let mut g = vec![0.0f32; outputs];
        match (self.slots[index].kind, state) {
            (Element::Bed(_), ElementState::Bed(s)) => {
                let k = if s.active { linear(s.gain) } else { 0.0 };
                for (o, b) in g.iter_mut().zip(&self.slots[index].bed) {
                    *o = (k * b) as f32;
                }
            }
            (Element::Object, ElementState::Object(s)) => {
                let k = if s.active { linear(s.gain) } else { 0.0 };
                self.panner.gains(room_position(s.pos), &mut self.scratch);
                for (&o, v) in self.panned.iter().zip(&self.scratch) {
                    g[o] = (k * v) as f32;
                }
            }
            (Element::Silent, _) => {}
            _ => return Err(RenderError::KindMismatch(index)),
        }
        Ok(g)
    }

    /// Queues a state for element `index` from sample `sample_pos` on.
    /// Events of an element are taken in the order they are pushed; one for a
    /// sample already rendered takes effect at the next sample rendered.
    ///
    /// # Errors
    /// An index out of range, or a state of the other kind.
    pub fn push(
        &mut self,
        index: usize,
        sample_pos: u64,
        state: &ElementState,
    ) -> Result<(), RenderError> {
        if index >= self.slots.len() {
            return Err(RenderError::UnknownElement(index));
        }
        let gains = self.gains(index, state)?;
        let target = if self.slots[index].kind == Element::Object {
            self.target(state)
        } else {
            None
        };
        let ramp = match state {
            ElementState::Bed(s) => s.ramp,
            ElementState::Object(s) => s.ramp,
        };
        if sample_pos < self.position {
            self.late += 1;
        }
        self.slots[index].pending.push_back(Change {
            at: sample_pos,
            gains,
            ramp: u64::from(ramp),
            target,
        });
        Ok(())
    }

    /// Queues an event of the programme model, addressed by element id.
    ///
    /// # Errors
    /// An id no element has, or a state of the other kind.
    pub fn push_event(&mut self, event: &Event) -> Result<(), RenderError> {
        let index = *self
            .ids
            .get(&event.id)
            .ok_or(RenderError::UnknownId(event.id))?;
        self.push(index, event.sample_pos, &event.state)
    }

    /// Renders the next frames: `input` holds [`Self::elements`] samples per
    /// frame (full scale 1.0), `output` receives the layout's channels per
    /// frame, overwritten.
    ///
    /// # Panics
    /// If `input` is not whole frames or `output` is not the same number of
    /// frames of the layout.
    pub fn render(&mut self, input: &[f32], output: &mut [f32]) {
        let n = self.slots.len();
        let outs = self.layout.channels();
        let frames = if n == 0 {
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
            ..
        } = self;
        for (e, slot) in slots.iter_mut().enumerate() {
            let mut s = 0usize;
            while s < frames {
                let now = pos + s as u64;
                while slot.pending.front().is_some_and(|c| c.at <= now) {
                    let change = slot.pending.pop_front().expect("front exists");
                    slot.apply(change, now);
                }
                let next = slot
                    .pending
                    .front()
                    .map_or(frames, |c| (c.at - pos).min(frames as u64) as usize);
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
                            for (&c, g) in panned.iter().zip(scratch.iter()) {
                                row[c] += (k * g) as f32 * x;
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
    use crate::layout::layout;
    use oadec_spatial::program::{BedState, ObjectState};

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

    fn one_object(layout_name: &str) -> Renderer {
        Renderer::new(
            layout(layout_name).unwrap(),
            &[ElementSpec {
                id: Some(10),
                kind: Element::Object,
            }],
        )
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
            ..RenderOptions::default()
        };
        let mut r = Renderer::with_options(l, &spec, options);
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
        let mut r = Renderer::with_options(l, &spec, options);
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
        );
        r.push(0, 0, &bed(Gain::Db(-6), 0)).unwrap();
        let mut off = bed(Gain::Db(0), 0);
        if let ElementState::Bed(b) = &mut off {
            b.active = false;
        }
        r.push(0, 1, &off).unwrap();
        r.push(0, 2, &bed(Gain::MinusInfinity, 0)).unwrap();
        let out = run(&mut r, &[1.0; 3]);
        let g = (10f64.powf(-6.0 / 20.0) * std::f64::consts::FRAC_1_SQRT_2) as f32;
        let ls = l.index("Ls").unwrap();
        assert_eq!(out[0], g, "the side bed of 5.1 is split front and back");
        assert_eq!(out[ls], g);
        assert!(out[6..].iter().all(|v| *v == 0.0));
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
        let mut r = Renderer::for_program(l, &program);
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
        // L bed 1, LFE 2, ISF 4 (ignored), object 8
        let out = run(&mut r, &[1.0, 2.0, 4.0, 8.0]);
        assert_eq!(out, [1.0, 0.0, 0.0, 2.0, 0.0, 8.0]);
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
}
