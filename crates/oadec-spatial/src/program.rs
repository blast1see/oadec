//! The object-audio program: which elements exist and what their metadata is
//! at every instant, built from Object Audio Metadata payloads on a sample clock.

use std::collections::BTreeMap;

use oadec_emdf::oamd::{
    BedChannel, Distance, ELEMENT_EXTENDED_OBJECT, Element, Gain, Oamd, ObjectElement,
    ObjectInfoBlock, ProgramAssignment, ScreenRef, TRIM_CONFIGS, TrimConfig, TrimElement,
};
use thiserror::Error;

use crate::loss::{LossKind, LossLedger};

/// Errors of the program model.
#[derive(Debug, Error)]
pub enum ProgramError {
    /// The payload describes a different program than the one being built.
    #[error("program changed: {0}")]
    ProgramChanged(String),
    /// A payload has no object element.
    #[error("payload without an object element")]
    NoObjectElement,
    /// No payload has said what the programme is yet, and this one cannot: it
    /// is not whole, and describes another number of elements than the PCM has
    /// columns ([`names_programme`]).
    #[error(
        "the first payload is not whole and describes {described} elements for {columns} columns"
    )]
    BrokenFirst {
        /// The elements the payload describes.
        described: usize,
        /// The columns of the PCM.
        columns: usize,
    },
}

/// Whether what `oamd` says of the programme can be right for a stream whose
/// PCM has `columns` columns: it has an object element, and it describes as
/// many elements or each of its own is within its declared size. An encoder
/// writes the first payload of a segment with another payload's size, so one
/// that is not whole is no reason by itself, and a sound one of another count
/// is what the stream says. The count is all that is asked of one that is not
/// whole: damage that leaves it and makes other beds and objects of it is not
/// found here.
#[must_use]
pub fn names_programme(oamd: &Oamd, columns: usize) -> bool {
    oamd.object_element().is_some()
        && (Program::from_oamd(oamd).elements() == columns
            || oamd.elements.iter().all(|e| e.size_ok))
}

/// Judges `oamd` as the next payload of a programme and gives its object
/// element. `first` is the programme the first payload taken described, and is
/// set by it: one that is refused leaves it as it is.
///
/// # Errors
/// When the payload describes other beds or objects than the first one did,
/// and when it has no object element: either way nothing can be made of it.
pub fn take_payload<'a>(
    first: &mut Option<Program>,
    oamd: &'a Oamd,
) -> Result<&'a ObjectElement, ProgramError> {
    let program = Program::from_oamd(oamd);
    if let Some(p) = first
        && *p != program
    {
        return Err(ProgramError::ProgramChanged(format!(
            "{} beds / {} objects became {} beds / {} objects",
            p.beds.len(),
            p.dynamic_objects,
            program.beds.len(),
            program.dynamic_objects
        )));
    }
    let objects = oamd.object_element().ok_or(ProgramError::NoObjectElement)?;
    first.get_or_insert(program);
    Ok(objects)
}

/// [`take_payload`] for a PCM of `columns` columns: until a payload is taken,
/// one that cannot say what the programme is ([`names_programme`]) is refused.
/// Where nothing has said how many columns there are, they are those of the
/// first payload, whatever becomes of it, as an output of JOC has them.
fn judge<'a>(
    first: &mut Option<Program>,
    columns: &mut Option<usize>,
    oamd: &'a Oamd,
) -> Result<&'a ObjectElement, ProgramError> {
    if first.is_none() {
        let described = Program::from_oamd(oamd).elements();
        let columns = *columns.get_or_insert(described);
        if oamd.object_element().is_some() && !names_programme(oamd, columns) {
            return Err(ProgramError::BrokenFirst { described, columns });
        }
    }
    take_payload(first, oamd)
}

/// What a programme asks of each of its payloads before anything is made of
/// one, for a command that judges a stream and writes nothing.
///
/// An object decode puts every payload on a [`Timeline`], which refuses one
/// without an object element, one that describes another programme than the
/// first it took, and before that one that cannot say what the programme is
/// ([`names_programme`]), and counts each refusal as a fault of what it
/// delivers. A command that only reads has no timeline, and has to make the
/// same refusals to say the same of the stream.
#[derive(Debug, Clone, Default)]
pub struct PayloadCheck {
    program: Option<Program>,
    columns: Option<usize>,
}

impl PayloadCheck {
    /// Says how many columns the PCM has that the payloads are for, as
    /// [`Timeline::set_columns`] does.
    pub fn set_columns(&mut self, columns: usize) {
        self.columns = Some(columns);
    }

    /// Judges `oamd`, the next payload of the programme.
    ///
    /// # Errors
    /// What [`Timeline::push`] gives.
    pub fn take(&mut self, oamd: &Oamd) -> Result<(), ProgramError> {
        judge(&mut self.program, &mut self.columns, oamd).map(|_| ())
    }
}

/// Samples per `block_offset_factor` step (ETSI TS 103 420 clause 5.3.2).
pub const BLOCK_OFFSET_STEP: u64 = 32;

/// DAMF element id of a bed channel: the ten slots of the 7.1.2 bed are 0..=9
/// (L R C LFE Ls Rs Lb Rb Tsl Tsr); other bed channels get ids from 130 up.
#[must_use]
pub fn bed_channel_id(channel: BedChannel) -> u32 {
    match channel {
        BedChannel::L => 0,
        BedChannel::R => 1,
        BedChannel::C => 2,
        BedChannel::LFE => 3,
        BedChannel::Ls => 4,
        BedChannel::Rs => 5,
        BedChannel::Lb => 6,
        BedChannel::Rb => 7,
        BedChannel::Tsl => 8,
        BedChannel::Tsr => 9,
        BedChannel::Tfl => 130,
        BedChannel::Tfr => 131,
        BedChannel::Tbl => 132,
        BedChannel::Tbr => 133,
        BedChannel::Lw => 134,
        BedChannel::Rw => 135,
        BedChannel::LFE2 => 136,
    }
}

/// Name of a bed channel as DAMF files spell it.
#[must_use]
pub fn damf_channel_name(channel: BedChannel) -> &'static str {
    match channel {
        BedChannel::L => "L",
        BedChannel::R => "R",
        BedChannel::C => "C",
        BedChannel::LFE => "LFE",
        BedChannel::Ls => "Lss",
        BedChannel::Rs => "Rss",
        BedChannel::Lb => "Lrs",
        BedChannel::Rb => "Rrs",
        BedChannel::Tfl => "Lfh",
        BedChannel::Tfr => "Rfh",
        BedChannel::Tsl => "Lts",
        BedChannel::Tsr => "Rts",
        BedChannel::Tbl => "Lrh",
        BedChannel::Tbr => "Rrh",
        BedChannel::Lw => "Lw",
        BedChannel::Rw => "Rw",
        BedChannel::LFE2 => "LFE2",
    }
}

/// The ten channels of the standard 7.1.2 bed, in slot order.
pub const STANDARD_BED: [BedChannel; 10] = [
    BedChannel::L,
    BedChannel::R,
    BedChannel::C,
    BedChannel::LFE,
    BedChannel::Ls,
    BedChannel::Rs,
    BedChannel::Lb,
    BedChannel::Rb,
    BedChannel::Tsl,
    BedChannel::Tsr,
];

/// The order of the channels of a DAMF bed: the one Dolby's encoder takes
/// them in ("SMPTE/ITU order" in its message; round 8, M9.23: a 16-channel
/// set with Lts and Rts before Lfh and Rfh was refused, the same bed in this
/// order taken), by DAMF's names L R C LFE Lss Rss Lrs Rrs Lfh Rfh Lts Rts
/// Lrh Rrh Lw Rw. It is also the order of TS 103 420 tables 12 and 13, in
/// which the parser lists a bed; LFE2, last there, is last here (no
/// measurement has had one).
pub const DAMF_BED_ORDER: [BedChannel; 17] = [
    BedChannel::L,
    BedChannel::R,
    BedChannel::C,
    BedChannel::LFE,
    BedChannel::Ls,
    BedChannel::Rs,
    BedChannel::Lb,
    BedChannel::Rb,
    BedChannel::Tfl,
    BedChannel::Tfr,
    BedChannel::Tsl,
    BedChannel::Tsr,
    BedChannel::Tbl,
    BedChannel::Tbr,
    BedChannel::Lw,
    BedChannel::Rw,
    BedChannel::LFE2,
];

/// First DAMF id of the dynamic objects.
pub const FIRST_OBJECT_ID: u32 = 10;

/// How the intermediate-spatial-format elements of a programme are treated.
/// Neither DAMF nor the Dolby Atmos master ADM profile can represent them, and
/// TS 103 420 gives only the ring composition of each ISF type, not positions,
/// so there is nothing faithful to map them to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsfPolicy {
    /// Refuse to write the output (the default): an output missing whole
    /// elements should not appear on its own.
    #[default]
    Error,
    /// Write the beds and dynamic objects without the ISF elements and count
    /// the loss.
    Drop,
}

/// ISF types of TS 103 420 table 11b by `intermediate_spatial_format_idx`, in
/// stacked-ring notation (mid, upper, lower and zenith objects); 6 and 7 are
/// reserved.
pub const ISF_TYPES: [&str; 6] = [
    "SR3.1.0.0",
    "SR5.3.0.0",
    "SR7.3.0.0",
    "SR9.5.0.0",
    "SR7.5.3.0",
    "SR15.9.5.1",
];

/// What a program consists of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// Bed instances, each a list of channels in stream order.
    pub beds: Vec<Vec<BedChannel>>,
    /// `intermediate_spatial_format_idx` when ISF objects are present.
    pub isf_index: Option<u8>,
    /// ISF objects (not representable in DAMF or ADM; see [`IsfPolicy`]).
    pub isf_objects: usize,
    /// Dynamic objects.
    pub dynamic_objects: usize,
}

impl Program {
    /// Derives the program from a payload.
    #[must_use]
    pub fn from_oamd(oamd: &Oamd) -> Self {
        Self {
            beds: oamd
                .program
                .beds
                .iter()
                .map(|b| b.channels.clone())
                .collect(),
            isf_index: oamd.program.isf_index,
            isf_objects: oamd.program.isf_objects(),
            dynamic_objects: oamd.program.dynamic_objects,
        }
    }

    /// Whether a payload with this assignment is of the same programme.
    #[must_use]
    pub fn is_of(&self, program: &ProgramAssignment) -> bool {
        self.isf_index == program.isf_index
            && self.dynamic_objects == program.dynamic_objects
            && self
                .beds
                .iter()
                .eq(program.beds.iter().map(|b| &b.channels))
    }

    /// Name of the ISF type (table 11b) when the programme has ISF objects and
    /// the index is not reserved.
    #[must_use]
    pub fn isf_type(&self) -> Option<&'static str> {
        self.isf_index
            .and_then(|i| ISF_TYPES.get(usize::from(i & 7)).copied())
    }

    /// Elements in stream order: bed channels, ISF objects, dynamic objects.
    #[must_use]
    pub fn elements(&self) -> usize {
        self.beds.iter().map(Vec::len).sum::<usize>() + self.isf_objects + self.dynamic_objects
    }

    /// Bed channels in stream order.
    #[must_use]
    pub fn bed_channels(&self) -> Vec<BedChannel> {
        self.beds.iter().flatten().copied().collect()
    }

    /// The first bed channel that more than one bed instance carries. An
    /// element id and an output channel belong to a channel's name, so the
    /// second instance's channel would overwrite the first's: the writers
    /// refuse such a programme (TS 103 420 V1.2.1 clauses 5.6.0.9 and 5.6.0.10
    /// allow more than one instance and say nothing against it).
    #[must_use]
    pub fn repeated_bed_channel(&self) -> Option<BedChannel> {
        let channels = self.bed_channels();
        channels
            .iter()
            .enumerate()
            .find(|(i, ch)| channels[..*i].contains(ch))
            .map(|(_, &ch)| ch)
    }

    /// DAMF id of element `index` (stream order).
    #[must_use]
    pub fn element_id(&self, index: usize) -> Option<u32> {
        let beds = self.bed_channels();
        if index < beds.len() {
            return Some(bed_channel_id(beds[index]));
        }
        let rest = index - beds.len();
        if rest < self.isf_objects {
            return None;
        }
        Some(FIRST_OBJECT_ID + (rest - self.isf_objects) as u32)
    }
}

/// Horizontal zone constraint names as DAMF spells them.
#[must_use]
pub fn zones_name(idx: u8) -> &'static str {
    match idx {
        1 => "no back",
        2 => "no sides",
        3 => "center back",
        4 => "screen only",
        5 => "surround only",
        _ => "all",
    }
}

/// Metadata of a dynamic object at one instant, in DAMF terms.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectState {
    /// The object carries audio.
    pub active: bool,
    /// Position in DAMF room coordinates: x −1 (left) … 1 (right), y −1 (back)
    /// … 1 (front), z 0 (floor) … 1 (ceiling).
    pub pos: [f32; 3],
    /// Channel lock.
    pub snap: bool,
    /// Top/bottom zone allowed.
    pub elevation: bool,
    /// Horizontal zone constraint index.
    pub zones: u8,
    /// Object size as OAMD codes it: width, depth, height in 0..=1. DAMF has
    /// one `size` and the ADM profile requires the three to be identical, so
    /// the writers emit [`ObjectState::uniform_size`] and count the events
    /// whose axes differ.
    pub size: [f32; 3],
    /// Priority ("importance").
    pub importance: f32,
    /// Gain.
    pub gain: Gain,
    /// Ramp length in samples.
    pub ramp: u32,
    /// Trim bypass.
    pub trim_bypass: bool,
    /// Screen factor (0 = room referenced).
    pub screen_factor: f32,
    /// Depth factor.
    pub depth_factor: f32,
}

impl ObjectState {
    /// The one size the outputs can carry: the width (the first axis), which
    /// is what a uniform OAMD size sets for all three.
    #[must_use]
    pub const fn uniform_size(&self) -> f32 {
        self.size[0]
    }

    /// Whether depth or height differ from the width, so that the written
    /// size loses something.
    #[must_use]
    pub fn size_axes_differ(&self) -> bool {
        self.size[1] != self.size[0] || self.size[2] != self.size[0]
    }
}

/// Metadata of a bed channel at one instant.
#[derive(Debug, Clone, PartialEq)]
pub struct BedState {
    /// The channel carries audio.
    pub active: bool,
    /// Priority.
    pub importance: f32,
    /// Gain.
    pub gain: Gain,
    /// Ramp length in samples.
    pub ramp: u32,
    /// Trim bypass.
    pub trim_bypass: bool,
}

/// State of any element.
#[derive(Debug, Clone, PartialEq)]
pub enum ElementState {
    /// A bed channel.
    Bed(BedState),
    /// A dynamic object.
    Object(ObjectState),
}

/// One metadata event: an element takes a new state at a sample position.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// DAMF element id.
    pub id: u32,
    /// Sample position (emitted samples since the start of the output).
    pub sample_pos: u64,
    /// The full state from this instant on.
    pub state: ElementState,
    /// The state before this event, when the element had one.
    pub previous: Option<ElementState>,
}

impl Event {
    /// Whether the event is one for differing from the state before it alone.
    /// The first of an element is one whatever it says, and a repetition of
    /// the state before it comes only where every update is asked for
    /// ([`Timeline::keep_all`]).
    pub(crate) fn unasked(&self) -> bool {
        self.previous.as_ref().is_some_and(|p| *p != self.state)
    }
}

/// Converts an OAMD room position to DAMF coordinates.
#[must_use]
pub fn damf_position(p: [f32; 3]) -> [f32; 3] {
    [(p[0] - 0.5) * 2.0, (0.5 - p[1]) * 2.0, p[2]]
}

fn object_state(
    block: &ObjectInfoBlock,
    ext: [i8; 3],
    ramp: u32,
    trim_bypass: bool,
) -> ObjectState {
    let r = &block.render;
    ObjectState {
        active: !block.not_active,
        pos: damf_position(r.position(ext)),
        snap: r.snap,
        elevation: r.enable_elevation,
        zones: r.zone_constraints,
        size: r.size,
        importance: block.basic.priority,
        gain: block.basic.gain,
        ramp,
        trim_bypass,
        screen_factor: r.screen_ref.map_or(0.0, |s| s.screen_factor),
        depth_factor: r.screen_ref.map_or(0.25, |s| s.depth_factor),
    }
}

/// What a dynamic object's update says that neither output writes today: kept
/// beside the reduced state so that an output which can carry it (a BS.2076
/// mode, an event spool) finds it, and kept out of [`ObjectState`] so that it
/// can never decide whether an update is an event. An update that changes only
/// one of these is no event, and the files the writers make do not change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extras {
    /// `object_distance`, [`Distance::Unspecified`] when the update says none.
    pub distance: Distance,
    /// `object_divergence` of the extended object element, 0 when absent.
    pub divergence: f32,
    /// The screen reference as coded. [`ObjectState::screen_factor`] and
    /// [`ObjectState::depth_factor`] stay what DAMF writes; this is the flag
    /// itself (a coded `screen_factor` is never 0, so the two agree).
    pub screen_ref: Option<ScreenRef>,
}

impl Default for Extras {
    fn default() -> Self {
        Self {
            distance: Distance::Unspecified,
            divergence: 0.0,
            screen_ref: None,
        }
    }
}

/// Accumulates events from payloads and keeps the state of every element.
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    double_rate: bool,
    /// The columns of the PCM, where they are known.
    columns: Option<usize>,
    /// The program, fixed by the first payload.
    pub program: Option<Program>,
    /// Current state per element id.
    pub current: BTreeMap<u32, ElementState>,
    /// Events emitted so far.
    pub events: u64,
    /// Payloads that restated the current state without a timing change.
    pub restatements: u64,
    /// Payloads seen.
    pub payloads: u64,
    /// Emit every update as an event, even when nothing changed.
    pub keep_all: bool,
    /// Events whose sample position was earlier than the previous event of the
    /// same element (a timeline that runs backwards is a bug or a branch).
    pub out_of_order: u64,
    /// What the programme model itself does not carry: distance, divergence
    /// and trim configurations reach neither DAMF nor the ADM profile, and a
    /// warp mode other than the one the output reads as is lost. They are
    /// counted here, where they are dropped.
    pub losses: LossLedger,
    /// The warp mode the output signals. `None` is an output that says nothing,
    /// which Dolby's encoders read as [`WarpMode::Warping`].
    pub signalled_warp: Option<WarpMode>,
    /// The trim configurations the output was given to write
    /// (`DamfOptions::trim`, opt-in). `None`, the default, is an output that
    /// writes none, and every configuration set of `global_trim_mode` 2 is
    /// counted as dropped, once per change. With a set given, the output
    /// carries [`written_trim`] of it, and what a payload's trim element
    /// declares ([`declared_trim`]: a set of mode 2, the nine disabled of
    /// mode 1, or the default trims of mode 0 and of the reserved mode 3)
    /// is counted, once per change of it, only when it is not that: another
    /// set, one with a field the output does not write, or the default trims
    /// under a header that writes a set.
    pub signalled_trim: Option<Vec<TrimConfig>>,
    /// What each dynamic object's last update said that the outputs do not
    /// write (see [`Extras`]), by element id. Not part of the reduced state:
    /// an update that changes only these is no event, and this map is how
    /// such an update is still counted, once.
    pub extras: BTreeMap<u32, Extras>,
    /// The trim configurations of the last trim element when its
    /// `global_trim_mode` was 2; `None` when it was another mode, and when no
    /// payload has had a trim element.
    pub trim: Option<Vec<TrimConfig>>,
    /// `b_bed_chan_distribute` of the last payload. Kept here and not in
    /// [`Program`], whose equality judges whether a payload belongs to the
    /// programme: a stream that changes the flag is not refused for it.
    pub bed_chan_distribute: Option<bool>,
    last_pos: BTreeMap<u32, u64>,
    last_warp: Option<u8>,
    last_trim: Option<Vec<TrimConfig>>,
    /// What the last trim element declared ([`declared_trim`]), for an
    /// output given a set to write; `None` before the first.
    last_declared: Option<Option<Vec<TrimConfig>>>,
    /// The elements of the last payload the timeline did not read
    /// (`oa_element_id_idx`, `alternate_object_data_id_idx`), the ids of its
    /// elements without a syntax, and its reserved data: each counted once
    /// per change.
    last_alternate: Vec<(u8, Option<u8>)>,
    /// The additional table data of the last update of each element, by its
    /// index in stream order (ISF objects have no element id).
    last_table_data: BTreeMap<usize, Vec<u8>>,
    last_unknown: Vec<u8>,
    last_reserved: (Vec<u8>, Option<u8>),
    /// `oa_md_version_bits` of the last payload, and the two reserved bits of
    /// the last trim element (clauses 5.6.0.1 and 5.5.12).
    last_version: u8,
    last_reserved_trim_bits: u8,
    /// The (object, block) pairs of the last payload whose divergence was
    /// coded with the reserved `object_div_mode` 3, and those whose size was
    /// the reserved `object_size_idx` 3: each set counted once per change.
    last_reserved_divergence: Vec<(usize, usize)>,
    last_reserved_size: Vec<(usize, usize)>,
    /// The reserved codes of the last trim element (a payload without one
    /// keeps them, as it keeps [`Self::trim`]) and of the last payload's
    /// extended object element, each set counted once per change as the two
    /// above: the (configuration,
    /// field, code) of each `trim_surround` and `trim_height` of 0 to 3
    /// (tables 36 and 37), whether its `global_trim_mode` was the reserved
    /// 3 (table 33), and the (object, block) pairs of the extended object
    /// element whose `object_div_code` was the reserved 0 (table 42).
    last_reserved_trim: Vec<(usize, &'static str, u8)>,
    last_reserved_trim_mode: bool,
    last_reserved_divergence_code: Vec<(usize, usize)>,
}

/// How a programme asks to be rendered to speakers without the height it was
/// mixed for: the `warp_mode` of the trim element.
///
/// The names are what DAMF calls them and the codes what the stream carries,
/// both read from Dolby's encoder by giving it each name and reading the code
/// back. An output that names no mode is encoded as [`Self::Warping`], which is
/// not what most streams declare; see `docs/dolby-tools.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpMode {
    /// Direct render.
    Normal,
    /// Direct render with room balance.
    Warping,
    /// Dolby Pro Logic IIx.
    ProLogicIIx,
    /// Standard Lo/Ro.
    LoRo,
}

impl WarpMode {
    /// The mode of a stream's `warp_mode` code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Normal),
            1 => Some(Self::Warping),
            2 => Some(Self::ProLogicIIx),
            3 => Some(Self::LoRo),
            _ => None,
        }
    }

    /// The stream's `warp_mode` code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Warping => 1,
            Self::ProLogicIIx => 2,
            Self::LoRo => 3,
        }
    }

    /// The value of `warpMode` in a DAMF `.atmos` header.
    #[must_use]
    pub const fn damf_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warping => "warping",
            Self::ProLogicIIx => "ProLogicIIx",
            Self::LoRo => "LoRo",
        }
    }
}

/// The warp mode a payload declares; `None` when it has no trim element.
#[must_use]
pub fn declared_warp(oamd: &Oamd) -> Option<WarpMode> {
    oamd.trim_element()
        .and_then(|t| WarpMode::from_code(t.warp_mode))
}

/// The trim configurations a payload declares: those of its trim element
/// when its `global_trim_mode` is 2 (custom, table 33), in stream order
/// (index `3 * heights + surrounds`); the nine configurations disabled when
/// it is 1 (the trims disabled), which is what Dolby's encoders make of
/// nine configurations each `autoTrim: false` (round 8, M9.21 B); `None`
/// when it has no trim element or another mode, which declares the default
/// trims.
#[must_use]
pub fn declared_trim(oamd: &Oamd) -> Option<Vec<TrimConfig>> {
    oamd.trim_element().and_then(declared_set)
}

/// What a trim element declares: [`declared_trim`] of its payload.
fn declared_set(t: &TrimElement) -> Option<Vec<TrimConfig>> {
    match t.global_trim_mode {
        1 => Some(vec![
            TrimConfig {
                disable_trim: true,
                ..TrimConfig::default()
            };
            TRIM_CONFIGS
        ]),
        2 => Some(t.configs.clone()),
        _ => None,
    }
}

/// What a DAMF set carries of trim configurations: the set as the output
/// writes it (`DamfOptions::trim`), to its ninth configuration
/// (`TRIM_CONFIGS`, all a header names). Of a configuration with its own
/// trims, every trim and balance it gives a value for: the centre and
/// surround trims (round 7, M8.3), the height trim and the two balances
/// (round 8, M9.21 B). A disabled configuration is written as disabled and
/// nothing else (`autoTrim: false`, M9.21 B). One at its default, and one
/// with no value to write, are not written, which reads as the default; a
/// reserved surround or height code gives no value.
#[must_use]
pub fn written_trim(configs: &[TrimConfig]) -> Vec<TrimConfig> {
    configs
        .iter()
        .take(TRIM_CONFIGS)
        .map(written_config)
        .collect()
}

fn written_config(c: &TrimConfig) -> TrimConfig {
    let values = TrimConfig {
        centre_db: c.centre_db,
        surround_db: c.surround_db,
        height_db: c.height_db,
        balance_top_bottom: c.balance_top_bottom,
        balance_listener: c.balance_listener,
        ..TrimConfig::default()
    };
    if c.default_trim {
        TrimConfig {
            default_trim: true,
            ..TrimConfig::default()
        }
    } else if c.disable_trim {
        TrimConfig {
            disable_trim: true,
            ..TrimConfig::default()
        }
    } else if values == TrimConfig::default() {
        TrimConfig {
            default_trim: true,
            ..TrimConfig::default()
        }
    } else {
        values
    }
}

/// Whether an output given `signalled` carries `configs`: they are what it
/// writes of `signalled`.
fn carries(signalled: &[TrimConfig], configs: &[TrimConfig]) -> bool {
    written_trim(signalled) == configs
}

/// Whether an output given `signalled` carries what a trim element declares
/// (`declared`, [`declared_trim`]): a set it writes, or the default trims
/// under a header that writes none.
fn carries_declared(signalled: &[TrimConfig], declared: Option<&[TrimConfig]>) -> bool {
    match declared {
        Some(configs) => carries(signalled, configs),
        None => written_trim(signalled).iter().all(|c| c.default_trim),
    }
}

impl Timeline {
    /// Creates an empty timeline.
    #[must_use]
    pub fn new(keep_all: bool) -> Self {
        Self {
            keep_all,
            ..Self::default()
        }
    }

    /// Selects the OAMD clock for a TrueHD object set at the given PCM rate.
    pub fn set_truehd_rate(&mut self, rate: u32) {
        self.double_rate = matches!(rate, 88_200 | 96_000);
    }

    /// Says how many columns the PCM has that the payloads are for. A first
    /// payload that cannot say what the programme is ([`names_programme`]) is
    /// refused, and the next is the first. Without it, the columns are those of
    /// the first payload whatever its state.
    pub fn set_columns(&mut self, columns: usize) {
        self.columns = Some(columns);
    }

    fn sample_scale(&self) -> u32 {
        1 + u32::from(self.double_rate)
    }

    fn object_start(&self, base: u64, container_offset: u64, sample_offset: u16) -> u64 {
        // At double rate the container still carries a local offset, but
        // its low bit is discarded when it enters the OAMD clock.
        let container_offset = container_offset & !u64::from(self.double_rate);
        base + container_offset + u64::from(sample_offset) * u64::from(self.sample_scale())
    }

    /// First sample of the payload on the PCM clock, where its trims apply.
    #[must_use]
    pub fn payload_start(&self, base: u64, container_offset: u64, oamd: &Oamd) -> u64 {
        let sample_offset = oamd.object_element().map_or(0, |o| o.timing.sample_offset);
        self.object_start(base, container_offset, sample_offset)
    }

    /// Applies a payload whose first sample is `base` (emitted samples before
    /// the access unit or frame carrying it) plus `container_offset` (the
    /// container's `smploffst`), calling `emit` for every event.
    pub fn push(
        &mut self,
        oamd: &Oamd,
        base: u64,
        container_offset: u64,
        mut emit: impl FnMut(&Event),
    ) -> Result<usize, ProgramError> {
        self.push_with_block(oamd, base, container_offset, false, |event, _, _| {
            emit(event);
        })
    }

    /// Applies a payload as in [`Self::push`], with the zero-based payload
    /// block index alongside each emitted event. A render can request
    /// repeated updates with timing. The callback's last argument says
    /// whether the timeline counts the update as an event.
    pub fn push_with_block(
        &mut self,
        oamd: &Oamd,
        base: u64,
        container_offset: u64,
        timed_repeats: bool,
        mut emit: impl FnMut(&Event, usize, bool),
    ) -> Result<usize, ProgramError> {
        self.payloads += 1;
        let objects = judge(&mut self.program, &mut self.columns, oamd)?;
        // the programme of this payload, which is the programme of the first
        let program = Program::from_oamd(oamd);
        let ext = oamd.extended_object_element();
        let trim = oamd.trim_element();
        let object_count = objects.objects.len();
        let trim_bypass: Vec<bool> = match trim {
            Some(t) => match &t.disable_per_object {
                Some(v) => v.clone(),
                None => vec![t.global_trim_mode == 1; object_count],
            },
            None => vec![false; object_count],
        };
        let timing = &objects.timing;
        let at = self.object_start(base, container_offset, timing.sample_offset);
        self.note_payload_wide(oamd, objects, at);
        // Warp mode and explicit trims are payload-wide and change rarely: one
        // note per change, not one per payload.
        if let Some(t) = trim {
            self.trim = (t.global_trim_mode == 2).then(|| t.configs.clone());
            let reads_as = self.signalled_warp.unwrap_or(WarpMode::Warping).code();
            if t.warp_mode != reads_as && self.last_warp != Some(t.warp_mode) {
                self.losses.note(LossKind::WarpModeDropped, 0, at);
            }
            self.last_warp = Some(t.warp_mode);
            if let Some(signalled) = &self.signalled_trim {
                // An output that writes a set (opt-in): what the stream
                // declares, of any mode, is lost where the header does not
                // say it, once per change.
                let declared = declared_set(t);
                if self.last_declared.as_ref() != Some(&declared) {
                    if !carries_declared(signalled, declared.as_deref()) {
                        self.losses.note(LossKind::TrimConfigDropped, 0, at);
                    }
                    self.last_declared = Some(declared);
                }
            } else if t.global_trim_mode == 2 {
                if self.last_trim.as_deref() != Some(&t.configs[..]) {
                    self.losses.note(LossKind::TrimConfigDropped, 0, at);
                }
                self.last_trim = Some(t.configs.clone());
            }
        }
        let restates = timing.sample_offset == 0
            && timing
                .blocks
                .iter()
                .all(|b| b.block_offset_factor == 0 && b.ramp_duration == 0);
        if restates {
            self.restatements += 1;
        }
        let mut emitted = 0;
        let scale = self.sample_scale();
        for (blk, bt) in timing.blocks.iter().enumerate() {
            let pos = at + u64::from(bt.block_offset_factor) * BLOCK_OFFSET_STEP * u64::from(scale);
            let ramp = u32::from(bt.ramp_duration) * scale;
            for (index, updates) in objects.objects.iter().enumerate() {
                let Some(block) = updates.get(blk) else {
                    continue;
                };
                let table_data = &block.additional_table_data;
                let new_table_data =
                    !table_data.is_empty() && self.last_table_data.get(&index) != Some(table_data);
                self.last_table_data.insert(index, table_data.clone());
                let Some(id) = program.element_id(index) else {
                    // ISF objects have no DAMF representation and no event;
                    // their table data is counted when it appears or changes,
                    // under the ISF object's index, as `isf-dropped` names it.
                    if new_table_data {
                        let isf = index - program.bed_channels().len();
                        self.losses
                            .note(LossKind::AdditionalTableDataDropped, isf as u32, pos);
                    }
                    continue;
                };
                let state = if block.in_bed_or_isf {
                    ElementState::Bed(BedState {
                        active: !block.not_active,
                        importance: block.basic.priority,
                        gain: block.basic.gain,
                        ramp,
                        trim_bypass: trim_bypass[index],
                    })
                } else {
                    let steps = ext
                        .and_then(|x| x.ext_precision.as_ref())
                        .and_then(|v| v.get(index))
                        .and_then(|v| v.get(blk))
                        .copied()
                        .unwrap_or([0; 3]);
                    ElementState::Object(object_state(block, steps, ramp, trim_bypass[index]))
                };
                let previous = self.current.get(&id).cloned();
                let changed = match &previous {
                    None => true,
                    Some(p) => {
                        if restates && !self.keep_all {
                            // A restatement without timing re-asserts what is in
                            // force; only a genuine value change is an event.
                            differs_ignoring_ramp(p, &state)
                        } else {
                            *p != state
                        }
                    }
                };
                let is_event = changed || self.keep_all;
                // Counted as the distance is: on an event, and on an update
                // that is no event when the bytes appear or change.
                if !table_data.is_empty() && (is_event || new_table_data) {
                    self.losses
                        .note(LossKind::AdditionalTableDataDropped, id, pos);
                }
                if !block.in_bed_or_isf {
                    // Distance and divergence are not in the reduced state, so
                    // an update that changes only one of them is no event and
                    // the writers never see it; it is still an update whose
                    // meaning both outputs drop. Every event carrying the value
                    // is counted (an update the writer drops the value from),
                    // and an update that is no event is counted when the value
                    // appears or changes, not when a payload restates it.
                    let last = self.extras.get(&id).copied().unwrap_or_default();
                    let distance = block.render.distance;
                    if distance != Distance::Unspecified && (is_event || last.distance != distance)
                    {
                        self.losses.note(LossKind::DistanceDropped, id, pos);
                    }
                    let divergence = ext
                        .and_then(|x| x.divergence.as_ref())
                        .and_then(|v| v.get(index))
                        .and_then(|v| v.get(blk))
                        .copied()
                        .unwrap_or(0.0);
                    if divergence > 0.0 && (is_event || last.divergence != divergence) {
                        self.losses.note(LossKind::DivergenceDropped, id, pos);
                    }
                    self.extras.insert(
                        id,
                        Extras {
                            distance,
                            divergence,
                            screen_ref: block.render.screen_ref,
                        },
                    );
                    // Table 20 reserves 6 and 7; DAMF names them all zones and
                    // the ADM writer writes no exclusion, as for 0.
                    if is_event && block.render.zone_constraints >= 6 {
                        self.losses.note(LossKind::ReservedZoneReadAsAll, id, pos);
                    }
                }
                if is_event || timed_repeats && !restates {
                    emit(
                        &Event {
                            id,
                            sample_pos: pos,
                            state: state.clone(),
                            previous,
                        },
                        blk,
                        is_event,
                    );
                }
                if is_event {
                    if let Some(&last) = self.last_pos.get(&id)
                        && pos < last
                    {
                        self.out_of_order += 1;
                    }
                    self.last_pos.insert(id, pos);
                    self.events += 1;
                    emitted += 1;
                }
                self.current.insert(id, state);
            }
        }
        Ok(emitted)
    }
}

impl Timeline {
    /// Counts what a payload carries beside its object, trim and extended
    /// elements that no output has a place for: the elements the timeline
    /// does not read, the reserved data, the bed channel distribution flag.
    /// Each once per change, at `at`, the first sample of the payload.
    fn note_payload_wide(&mut self, oamd: &Oamd, objects: &ObjectElement, at: u64) {
        // The first element of each id with a syntax is the one read (see
        // `Oamd::object_element` and its siblings); any other is an alternate.
        // One that is read and says it is an alternate set (an id other than
        // 0) stands in for the default data, which the payload does not carry
        // there: that is counted too.
        //
        // The parser keeps an extended-object element it has no object
        // element to read against as its bytes (`Element::Unknown`, id 5).
        // After a second object element it is the extended data of that
        // alternate set, and is counted as such; before any object element it
        // has a syntax but nothing to read it against, and stays counted as an
        // element the timeline cannot read.
        let mut read: Vec<u8> = Vec::new();
        let mut alternate: Vec<(u8, Option<u8>)> = Vec::new();
        let mut unknown: Vec<u8> = Vec::new();
        let mut object_elements = 0usize;
        for e in &oamd.elements {
            if matches!(e.element, Element::Object(_)) {
                object_elements += 1;
            }
            match e.element {
                Element::Unknown(_) if e.id == ELEMENT_EXTENDED_OBJECT && object_elements >= 2 => {
                    alternate.push((e.id, e.alternate_id));
                }
                Element::Unknown(_) => unknown.push(e.id),
                _ if read.contains(&e.id) => alternate.push((e.id, e.alternate_id)),
                _ => {
                    read.push(e.id);
                    if e.alternate_id.is_some_and(|k| k != 0) {
                        alternate.push((e.id, e.alternate_id));
                    }
                }
            }
        }
        unknown.sort_unstable();
        unknown.dedup();
        if !alternate.is_empty() && alternate != self.last_alternate {
            self.losses
                .note(LossKind::AlternateObjectDataDropped, 0, at);
        }
        self.last_alternate = alternate;
        if !unknown.is_empty() && unknown != self.last_unknown {
            self.losses.note(LossKind::UnknownElementDropped, 0, at);
        }
        self.last_unknown = unknown;
        let reserved = (oamd.program.reserved_data.clone(), objects.reserved);
        if (!reserved.0.is_empty() || reserved.1.is_some()) && reserved != self.last_reserved {
            self.losses.note(LossKind::ReservedDataDropped, 0, at);
        }
        self.last_reserved = reserved;
        // A version other than 0 is read with the syntax of version 0
        // (`Oamd::version_is_known`): what it would have said is not known.
        if !oamd.version_is_known() && oamd.version != self.last_version {
            self.losses.note(LossKind::ReservedDataDropped, 0, at);
        }
        self.last_version = oamd.version;
        // Reserved codes the parser read on past (TS 103 420 V1.2.1 table 40,
        // `object_div_mode` 3, and table 17, `object_size_idx` 3): it applies
        // no value for them and marks them. What they would have said has no
        // place in either output; reserved data, counted payload-wide as the
        // rest of it is, once per change of the (object, block) pairs.
        let divergence: Vec<(usize, usize)> = oamd
            .extended_object_element()
            .map(|x| {
                x.reserved_divergence
                    .iter()
                    .map(|r| (r.object, r.block))
                    .collect()
            })
            .unwrap_or_default();
        if !divergence.is_empty() && divergence != self.last_reserved_divergence {
            self.losses.note(LossKind::ReservedDataDropped, 0, at);
        }
        self.last_reserved_divergence = divergence;
        let size: Vec<(usize, usize)> = objects
            .objects
            .iter()
            .enumerate()
            .flat_map(|(object, blocks)| {
                blocks
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| b.render.size_reserved)
                    .map(move |(block, _)| (object, block))
            })
            .collect();
        if !size.is_empty() && size != self.last_reserved_size {
            self.losses.note(LossKind::ReservedDataDropped, 0, at);
        }
        self.last_reserved_size = size;
        // Round 7 (option B): the trim codes tables 36 and 37 reserve give
        // no value, `global_trim_mode` 3 (table 33) and `object_div_code` 0
        // (table 42) are marked; each is reserved data of a source of its
        // own, counted once per change of its set as the two above are.
        //
        // The trim sets follow the trim: a payload without a trim element
        // leaves the trim in force and its last value (`push`), and so leaves
        // its reserved codes; a trim element of another mode or without them
        // is a change. The extended object element is not kept so: a payload
        // without it has no divergence, and none of its reserved codes either,
        // as the round 6 `object_div_mode` 3 set above has none.
        if let Some(trim) = oamd.trim_element() {
            let trim_codes: Vec<(usize, &'static str, u8)> = trim
                .configs
                .iter()
                .enumerate()
                .flat_map(|(cfg, c)| {
                    [
                        c.surround_reserved.map(|code| (cfg, "surround", code)),
                        c.height_reserved.map(|code| (cfg, "height", code)),
                    ]
                })
                .flatten()
                .collect();
            if !trim_codes.is_empty() && trim_codes != self.last_reserved_trim {
                self.losses.note(LossKind::ReservedDataDropped, 0, at);
            }
            self.last_reserved_trim = trim_codes;
            let trim_mode = trim.global_trim_mode == 3;
            if trim_mode && !self.last_reserved_trim_mode {
                self.losses.note(LossKind::ReservedDataDropped, 0, at);
            }
            self.last_reserved_trim_mode = trim_mode;
            if trim.reserved != 0 && trim.reserved != self.last_reserved_trim_bits {
                self.losses.note(LossKind::ReservedDataDropped, 0, at);
            }
            self.last_reserved_trim_bits = trim.reserved;
        }
        let divergence_code: Vec<(usize, usize)> = oamd
            .extended_object_element()
            .map(|x| {
                x.reserved_divergence_codes
                    .iter()
                    .map(|r| (r.object, r.block))
                    .collect()
            })
            .unwrap_or_default();
        if !divergence_code.is_empty() && divergence_code != self.last_reserved_divergence_code {
            self.losses.note(LossKind::ReservedDataDropped, 0, at);
        }
        self.last_reserved_divergence_code = divergence_code;
        let distribute = oamd.program.bed_chan_distribute;
        if distribute && self.bed_chan_distribute != Some(true) {
            self.losses.note(LossKind::BedDistributeDropped, 0, at);
        }
        self.bed_chan_distribute = Some(distribute);
    }
}

fn differs_ignoring_ramp(a: &ElementState, b: &ElementState) -> bool {
    match (a, b) {
        (ElementState::Bed(x), ElementState::Bed(y)) => {
            let mut y = y.clone();
            y.ramp = x.ramp;
            *x != y
        }
        (ElementState::Object(x), ElementState::Object(y)) => {
            let mut y = y.clone();
            y.ramp = x.ramp;
            *x != y
        }
        _ => true,
    }
}

/// Whether a payload carries a usable object element.
#[must_use]
pub fn has_object_element(oamd: &Oamd) -> bool {
    oamd.elements
        .iter()
        .any(|e| matches!(e.element, Element::Object(_)))
}

#[cfg(test)]
mod tests {
    use oadec_emdf::oamd::ElementMd;

    use super::*;

    /// An assignment is of a programme where every part of it is, as the
    /// programme made of it would be the same.
    #[test]
    fn an_assignment_is_of_the_programme_it_makes_and_of_no_other() {
        let bed = |channels: &[BedChannel]| oadec_emdf::oamd::Bed {
            lfe_only: false,
            standard: true,
            channels: channels.to_vec(),
        };
        let one = ProgramAssignment {
            beds: vec![bed(&[BedChannel::LFE])],
            isf_index: Some(0),
            dynamic_objects: 11,
            ..ProgramAssignment::default()
        };
        let made = [
            one.clone(),
            ProgramAssignment {
                beds: vec![bed(&[BedChannel::C])],
                ..one.clone()
            },
            ProgramAssignment {
                beds: vec![bed(&[BedChannel::LFE]); 2],
                ..one.clone()
            },
            ProgramAssignment {
                isf_index: Some(1),
                ..one.clone()
            },
            ProgramAssignment {
                dynamic_objects: 15,
                ..one
            },
        ];
        let programs = made.clone().map(|program| {
            Program::from_oamd(&Oamd {
                version: 0,
                object_count: program.objects(),
                program,
                alternate_object_data_present: false,
                elements: Vec::new(),
                padding_bits: 0,
                padding_zero: true,
            })
        });
        for (a, program) in programs.iter().enumerate() {
            for (b, assignment) in made.iter().enumerate() {
                assert_eq!(program.is_of(assignment), a == b, "{a} and {b}");
                assert_eq!(program == &programs[b], a == b, "{a} and {b}");
            }
        }
    }

    /// DAMF's bed order is the order the parser lists a bed in (tables 12
    /// and 13), so one bed instance written as coded is in that order too.
    #[test]
    fn the_damf_bed_order_is_the_order_of_tables_12_and_13() {
        assert_eq!(DAMF_BED_ORDER, BedChannel::ALL);
    }

    #[test]
    fn bed_ids_follow_the_ten_slot_layout() {
        assert_eq!(bed_channel_id(BedChannel::L), 0);
        assert_eq!(bed_channel_id(BedChannel::Tsr), 9);
        assert_eq!(bed_channel_id(BedChannel::Tfl), 130);
        assert_eq!(bed_channel_id(BedChannel::LFE2), 136);
        let p = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 3,
        };
        assert_eq!(p.element_id(0), Some(3));
        assert_eq!(p.element_id(1), Some(10));
        assert_eq!(p.element_id(3), Some(12));
        assert_eq!(p.elements(), 4);
    }

    /// One payload carrying `sample_offset` and one update block with the
    /// given `block_offset_factor`, for a one-object programme.
    fn one_update(sample_offset: u16, block_offset_factor: u8) -> Oamd {
        use oadec_emdf::oamd::{
            BasicInfo, BlockTiming, Element, ElementMd, ObjectElement, ObjectInfoBlock,
            ProgramAssignment, RenderInfo, Status, UpdateTiming,
        };
        Oamd {
            version: 0,
            object_count: 1,
            program: ProgramAssignment {
                dyn_object_only: true,
                dynamic_objects: 1,
                ..ProgramAssignment::default()
            },
            alternate_object_data_present: false,
            elements: vec![ElementMd {
                id: 1,
                size_bytes: 1,
                alternate_id: None,
                discard_unknown: false,
                element: Element::Object(ObjectElement {
                    timing: UpdateTiming {
                        sample_offset,
                        blocks: vec![BlockTiming {
                            block_offset_factor,
                            ramp_duration: 0,
                        }],
                    },
                    reserved: None,
                    objects: vec![vec![ObjectInfoBlock {
                        not_active: false,
                        in_bed_or_isf: false,
                        basic_status: Status::Full,
                        basic: BasicInfo::DEFAULT,
                        render_status: Status::Full,
                        render: RenderInfo::DEFAULT,
                        additional_table_data: Vec::new(),
                    }]],
                }),
                size_ok: true,
                padding_bits: 0,
                padding_zero: true,
            }],
            padding_bits: 0,
            padding_zero: true,
        }
    }

    /// One more element of a payload: a trim or extended-object element.
    fn element_md(id: u8, element: Element) -> ElementMd {
        ElementMd {
            id,
            size_bytes: 1,
            alternate_id: None,
            discard_unknown: false,
            element,
            size_ok: true,
            padding_bits: 0,
            padding_zero: true,
        }
    }

    /// Clause 5.3.2: `start_sample = sample_offset + 32 * block_offset_factor`.
    /// The other public decoder reads `sample_offset` and drops the second
    /// term, which puts one event in five 32 samples early on real streams.
    #[test]
    fn an_update_starts_at_sample_offset_plus_thirty_two_per_block_factor() {
        for (base, container, so, bof) in [
            (0, 0, 0, 0),
            (0, 0, 24, 0),
            (0, 0, 0, 1),
            (0, 0, 8, 1),
            (0, 0, 0, 63),
            (1536, 0, 16, 2),
            (1536, 40, 31, 7),
        ] {
            let oamd = one_update(so, bof);
            let mut t = Timeline::new(true);
            let mut seen = Vec::new();
            t.push(&oamd, base, container, |e| seen.push(e.sample_pos))
                .expect("the payload is well formed");
            assert_eq!(seen.len(), 1, "one object, one update block");
            assert_eq!(
                seen[0],
                base + container + u64::from(so) + u64::from(bof) * 32,
                "base {base}, container {container}, sample_offset {so}, block_offset_factor {bof}"
            );
        }
    }

    #[test]
    fn timed_repetitions_reach_a_render_with_their_payload_block() {
        let mut oamd = one_update(0, 1);
        let Element::Object(objects) = &mut oamd.elements[0].element else {
            unreachable!("one_update supplies an object element");
        };
        objects.timing.blocks[0].ramp_duration = 96;
        let mut second = objects.timing.blocks[0];
        second.block_offset_factor = 2;
        objects.timing.blocks.push(second);
        let repeated = objects.objects[0][0].clone();
        objects.objects[0].push(repeated);

        let mut timeline = Timeline::new(false);
        let mut seen = Vec::new();
        let counted = timeline
            .push_with_block(&oamd, 40, 0, true, |event, block, counted| {
                seen.push((event.sample_pos, block, counted));
            })
            .unwrap();
        assert_eq!(counted, 1);
        assert_eq!(seen, [(72, 0, true), (104, 1, false)]);

        let mut timeline = Timeline::new(false);
        let mut seen = Vec::new();
        timeline
            .push(&oamd, 40, 0, |event| seen.push(event.sample_pos))
            .unwrap();
        assert_eq!(seen, [72]);
    }

    #[test]
    fn truehd_double_rate_places_updates_and_losses_on_the_pcm_clock() {
        use oadec_emdf::oamd::BlockTiming;

        let mut oamd = one_update(17, 6);
        let Element::Object(objects) = &mut oamd.elements[0].element else {
            unreachable!("one_update supplies an object element");
        };
        objects.timing.blocks[0].ramp_duration = 64;
        for (factor, ramp) in [(7, 0), (8, 2047), (9, 2048)] {
            objects.timing.blocks.push(BlockTiming {
                block_offset_factor: factor,
                ramp_duration: ramp,
            });
            let update = objects.objects[0][0].clone();
            objects.objects[0].push(update);
        }
        oamd.elements.push(element_md(
            2,
            Element::Trim(TrimElement {
                warp_mode: WarpMode::LoRo.code(),
                reserved: 0,
                global_trim_mode: 0,
                configs: Vec::new(),
                disable_per_object: None,
            }),
        ));

        for (rate, scale, offset) in [
            (44_100, 1, 7),
            (48_000, 1, 7),
            (88_200, 2, 6),
            (96_000, 2, 6),
            (176_400, 1, 7),
            (192_000, 1, 7),
        ] {
            let mut timeline = Timeline::new(true);
            timeline.set_truehd_rate(rate);
            for base in [80, 160] {
                let start = base + offset + 17 * scale;
                let mut events = Vec::new();
                timeline
                    .push(&oamd, base, 7, |e| events.push(e.clone()))
                    .unwrap();
                assert_eq!(timeline.payload_start(base, 7, &oamd), start, "{rate}");
                assert_eq!(timeline.payload_start(base, 6, &oamd), start + 6 - offset);
                assert_eq!(events.len(), 4);
                for (index, (event, encoded_ramp)) in
                    events.iter().zip([64, 0, 2047, 2048]).enumerate()
                {
                    let ElementState::Object(state) = &event.state else {
                        panic!("expected an object update");
                    };
                    assert_eq!(event.sample_pos, start + (6 + index as u64) * 32 * scale);
                    assert_eq!(u64::from(state.ramp), encoded_ramp * scale);
                }
            }
            assert_eq!(
                timeline.losses.examples(LossKind::WarpModeDropped),
                &[(0, 80 + offset + 17 * scale)]
            );
        }
    }

    /// What a programme refuses a payload for, and that a command which only
    /// reads is told what a command which writes is told.
    #[test]
    fn a_payload_is_refused_without_an_object_element_and_for_another_programme() {
        let first = one_update(0, 0);
        let mut bare = one_update(0, 0);
        bare.elements.clear();
        // two objects, where the first payload described one
        let mut other = one_update(0, 0);
        other.program.dynamic_objects = 2;

        let mut check = PayloadCheck::default();
        assert!(check.take(&first).is_ok());
        assert!(check.take(&first).is_ok(), "the same programme again");
        assert!(matches!(
            check.take(&bare),
            Err(ProgramError::NoObjectElement)
        ));
        assert!(matches!(
            check.take(&other),
            Err(ProgramError::ProgramChanged(_))
        ));
        // the programme is the first payload's, whatever was refused since
        assert!(check.take(&first).is_ok());

        // a timeline refuses what the check refuses, and makes no event of it
        let mut timeline = Timeline::new(true);
        let mut events = 0;
        timeline
            .push(&first, 0, 0, |_| events += 1)
            .expect("the first payload is taken");
        let made = events;
        assert!(matches!(
            timeline.push(&bare, 1536, 0, |_| events += 1),
            Err(ProgramError::NoObjectElement)
        ));
        assert!(matches!(
            timeline.push(&other, 3072, 0, |_| events += 1),
            Err(ProgramError::ProgramChanged(_))
        ));
        assert_eq!(events, made);

        // a first payload that is refused has not said what the programme is:
        // that is the first one that is taken
        let mut check = PayloadCheck::default();
        for _ in 0..2 {
            assert!(matches!(
                check.take(&bare),
                Err(ProgramError::NoObjectElement)
            ));
        }
        assert!(check.take(&other).is_ok());
        assert!(matches!(
            check.take(&first),
            Err(ProgramError::ProgramChanged(_))
        ));
        // but where nothing else says how many columns there are, it has: one
        // of another count that is not whole is not the first either
        let mut check = PayloadCheck::default();
        assert!(check.take(&bare).is_err());
        other.elements[0].size_ok = false;
        assert!(matches!(
            check.take(&other),
            Err(ProgramError::BrokenFirst { .. })
        ));
        assert!(check.take(&first).is_ok());
    }

    /// Where the columns of the PCM are known, first payloads that are not whole
    /// and describe another number are passed over, and so are those without an
    /// object element whatever they describe: they make no event and no trim,
    /// and the next one says what the programme is. One that is whole, or of as
    /// many elements, is taken as without the columns. A check judges as a
    /// timeline does.
    #[test]
    fn r21_p8a_a_payload_that_is_refused_names_no_programme() {
        let of = |objects: usize, whole: bool| {
            let mut oamd = with_warp(2);
            oamd.program.dynamic_objects = objects;
            oamd.elements[0].size_ok = whole;
            oamd
        };
        let bare = |objects: usize| {
            let mut oamd = of(objects, true);
            oamd.elements.remove(0);
            oamd
        };
        for broken in [of(2, false), bare(2), bare(1)] {
            assert!(!names_programme(&broken, 1));
            let refused = |error| match error {
                Err(ProgramError::BrokenFirst {
                    described: 2,
                    columns: 1,
                }) => broken.object_element().is_some(),
                Err(ProgramError::NoObjectElement) => broken.object_element().is_none(),
                _ => false,
            };
            let mut timeline = Timeline::new(false);
            timeline.set_columns(1);
            let mut check = PayloadCheck::default();
            check.set_columns(1);
            for _ in 0..2 {
                let pushed = timeline.push(&broken, 0, 0, |event| panic!("{event:?}"));
                assert!(refused(pushed.map(|_| ())));
                assert!(refused(check.take(&broken)));
            }
            assert_eq!((&timeline.program, timeline.payloads), (&None, 2));
            assert!(timeline.losses.is_empty());
            // the next is the first, also one of another count
            let mut other = timeline.clone();
            assert_eq!(other.push(&of(3, true), 40, 0, |_| {}).unwrap(), 1);
            assert_eq!(timeline.push(&of(1, true), 40, 0, |_| {}).unwrap(), 1);
            assert!(check.take(&of(1, true)).is_ok());
            // behind a first one, a broken one is refused as any other is
            if Program::from_oamd(&broken).elements() == 2 {
                let changed = timeline.push(&broken, 80, 0, |_| {});
                assert!(matches!(changed, Err(ProgramError::ProgramChanged(_))));
                let changed = check.take(&broken);
                assert!(matches!(changed, Err(ProgramError::ProgramChanged(_))));
            }
        }
        for taken in [of(2, true), of(1, false)] {
            let mut timeline = Timeline::new(false);
            timeline.set_columns(1);
            assert_eq!(timeline.push(&taken, 0, 0, |_| {}).unwrap(), 1);
            assert_eq!(timeline.program, Some(Program::from_oamd(&taken)));
        }
        // without the columns the first is one that is not whole, too
        let mut timeline = Timeline::new(false);
        assert_eq!(timeline.push(&of(2, false), 0, 0, |_| {}).unwrap(), 1);
    }

    /// A payload whose trim element declares this warp mode.
    fn with_warp(code: u8) -> Oamd {
        use oadec_emdf::oamd::TrimElement;
        let mut oamd = one_update(0, 0);
        oamd.elements.push(element_md(
            8,
            Element::Trim(TrimElement {
                warp_mode: code,
                reserved: 0,
                global_trim_mode: 0,
                configs: Vec::new(),
                disable_per_object: None,
            }),
        ));
        oamd
    }

    /// The names and codes were measured: Dolby's encoder was given each name
    /// and the code was read back from what it wrote.
    #[test]
    fn warp_modes_have_the_names_and_codes_the_encoder_uses() {
        for (code, mode, name) in [
            (0, WarpMode::Normal, "normal"),
            (1, WarpMode::Warping, "warping"),
            (2, WarpMode::ProLogicIIx, "ProLogicIIx"),
            (3, WarpMode::LoRo, "LoRo"),
        ] {
            assert_eq!(WarpMode::from_code(code), Some(mode));
            assert_eq!(mode.code(), code);
            assert_eq!(mode.damf_name(), name);
        }
        assert_eq!(WarpMode::from_code(4), None);
    }

    /// With no warp mode in the output Dolby's encoder writes warping, so a
    /// stream declaring warping loses nothing and any other one does. With one
    /// in the output, the comparison is against that one.
    #[test]
    fn a_warp_mode_is_lost_when_the_output_reads_as_a_different_one() {
        use crate::loss::LossKind;
        let lost = |signalled: Option<WarpMode>, code: u8| {
            let mut t = Timeline::new(true);
            t.signalled_warp = signalled;
            t.push(&with_warp(code), 0, 0, |_| {}).expect("well formed");
            t.losses.count(LossKind::WarpModeDropped)
        };
        assert_eq!(lost(None, 0), 1, "normal, read back as warping");
        assert_eq!(lost(None, 1), 0, "warping, read back as warping");
        assert_eq!(lost(None, 2), 1, "Pro Logic IIx, read back as warping");
        assert_eq!(lost(None, 3), 1, "Lo/Ro, read back as warping");
        assert_eq!(lost(Some(WarpMode::Normal), 0), 0);
        assert_eq!(lost(Some(WarpMode::LoRo), 3), 0);
        assert_eq!(lost(Some(WarpMode::Normal), 3), 1);
        assert_eq!(lost(Some(WarpMode::Warping), 1), 0);
    }

    /// The output holds one warp mode, so a stream that changes it mid-way
    /// loses the change, once per change and not once per payload.
    #[test]
    fn a_warp_mode_changing_mid_stream_is_counted_per_change() {
        use crate::loss::LossKind;
        let mut t = Timeline::new(true);
        t.signalled_warp = Some(WarpMode::Normal);
        for (at, code) in [
            (0, 0),
            (1536, 0),
            (3072, 3),
            (4608, 3),
            (6144, 0),
            (7680, 2),
        ] {
            t.push(&with_warp(code), at, 0, |_| {})
                .expect("well formed");
        }
        assert_eq!(t.losses.count(LossKind::WarpModeDropped), 2);
    }

    /// What the stream itself declares, for an output that asks to keep it.
    #[test]
    fn the_declared_warp_mode_comes_from_the_trim_element() {
        assert_eq!(declared_warp(&with_warp(3)), Some(WarpMode::LoRo));
        assert_eq!(declared_warp(&with_warp(0)), Some(WarpMode::Normal));
        assert_eq!(declared_warp(&one_update(0, 0)), None, "no trim element");
    }

    /// The configurations a stream declares are those of a trim element of
    /// `global_trim_mode` 2 (custom, table 33); mode 1 (the trims disabled)
    /// declares the nine disabled, what Dolby's encoders make of nine
    /// configurations each `autoTrim: false` (round 8, M9.21 B); mode 0
    /// declares none, and neither does a payload without a trim element.
    #[test]
    fn the_declared_trim_configurations_are_those_of_a_custom_trim_element() {
        use oadec_emdf::oamd::TrimElement;
        let with_mode = |global_trim_mode: u8, configs: Vec<TrimConfig>| {
            let mut oamd = one_update(0, 0);
            oamd.elements.push(element_md(
                2,
                Element::Trim(TrimElement {
                    warp_mode: 1,
                    reserved: 0,
                    global_trim_mode,
                    configs,
                    disable_per_object: None,
                }),
            ));
            oamd
        };
        let mut custom = vec![
            TrimConfig {
                default_trim: true,
                ..TrimConfig::default()
            };
            oadec_emdf::oamd::TRIM_CONFIGS
        ];
        custom[4] = TrimConfig {
            centre_db: Some(-15.0),
            ..TrimConfig::default()
        };
        assert_eq!(
            declared_trim(&with_mode(2, custom.clone())),
            Some(custom.clone())
        );
        assert_eq!(declared_trim(&with_mode(0, Vec::new())), None);
        let disabled = TrimConfig {
            disable_trim: true,
            ..TrimConfig::default()
        };
        assert_eq!(
            declared_trim(&with_mode(1, Vec::new())),
            Some(vec![disabled; oadec_emdf::oamd::TRIM_CONFIGS])
        );
        assert_eq!(declared_trim(&one_update(0, 0)), None, "no trim element");
    }

    /// What a DAMF set carries of a configuration (round 8, M9.21 B): every
    /// trim and balance it has a value for, `b_disable_trim` alone, and
    /// nothing of one at its default. A reserved surround or height code
    /// gives no value and is not carried, and a configuration with nothing
    /// present has nothing to write and reads as the default. A
    /// configuration made by a caller, not by the parser, may be disabled
    /// and carry a trim; only the disable is written.
    #[test]
    fn a_set_carries_every_field_of_a_configuration_with_a_value() {
        use oadec_emdf::oamd::Balance;
        let default = TrimConfig {
            default_trim: true,
            ..TrimConfig::default()
        };
        let centre_surround = TrimConfig {
            centre_db: Some(-3.0),
            surround_db: Some(-6.0),
            ..TrimConfig::default()
        };
        let every = TrimConfig {
            height_db: Some(-6.0),
            balance_top_bottom: Some(Balance {
                sign: 1,
                amount: 0.5,
            }),
            balance_listener: Some(Balance {
                sign: -1,
                amount: 0.25,
            }),
            ..centre_surround
        };
        let with_reserved = TrimConfig {
            surround_db: None,
            surround_reserved: Some(2),
            ..every
        };
        let without_reserved = TrimConfig {
            surround_reserved: None,
            ..with_reserved
        };
        let disabled = TrimConfig {
            disable_trim: true,
            ..TrimConfig::default()
        };
        let disabled_with_trims = TrimConfig {
            disable_trim: true,
            ..centre_surround
        };
        let nothing = TrimConfig::default();
        assert_eq!(
            written_trim(&[
                default,
                centre_surround,
                every,
                with_reserved,
                disabled,
                disabled_with_trims,
                nothing
            ]),
            vec![
                default,
                centre_surround,
                every,
                without_reserved,
                disabled,
                disabled,
                default
            ]
        );
        assert!(carries(&[centre_surround], &[centre_surround]));
        assert!(carries(&[every], &[every]));
        assert!(carries(&[disabled], &[disabled]));
        assert!(carries(&[with_reserved], &[without_reserved]));
        assert!(!carries(&[with_reserved], &[with_reserved]));
        assert!(!carries(&[disabled_with_trims], &[disabled_with_trims]));
        assert!(!carries(&[nothing], &[nothing]));
        assert!(!carries(&[centre_surround], &[default]));
        assert!(!carries(&[centre_surround], &[centre_surround; 2]));
        // a reserved height code (table 37, codes 0 to 3) is no more
        // carried than a reserved surround code (review of stop 2b, F3)
        let with_height_reserved = TrimConfig {
            height_db: None,
            height_reserved: Some(3),
            ..every
        };
        let without_height_reserved = TrimConfig {
            height_reserved: None,
            ..with_height_reserved
        };
        let height_reserved_alone = TrimConfig {
            height_reserved: Some(0),
            ..TrimConfig::default()
        };
        assert_eq!(
            written_trim(&[with_height_reserved, height_reserved_alone]),
            vec![without_height_reserved, default]
        );
        assert!(carries(&[with_height_reserved], &[without_height_reserved]));
        assert!(!carries(&[with_height_reserved], &[with_height_reserved]));
        assert!(!carries(&[height_reserved_alone], &[height_reserved_alone]));
    }

    /// A trim element has nine configurations (`TRIM_CONFIGS`) and the
    /// writer names nine (review of stop 2, B5): of a longer set given by a
    /// caller, what is written and what is carried stop at the ninth, as the
    /// header does.
    #[test]
    fn a_set_is_written_and_carried_to_its_ninth_configuration() {
        use oadec_emdf::oamd::TRIM_CONFIGS;
        let centre = TrimConfig {
            centre_db: Some(-3.0),
            ..TrimConfig::default()
        };
        let ten = vec![centre; TRIM_CONFIGS + 1];
        let nine = vec![centre; TRIM_CONFIGS];
        assert_eq!(written_trim(&ten), nine);
        assert!(carries(&ten, &nine));
        assert!(!carries(&ten, &ten));
        assert!(carries(&nine, &nine));
    }

    /// Distance, divergence and trim configurations reach neither DAMF nor the
    /// ADM profile, and a warp mode only when asked for; the timeline counts
    /// them where it drops them.
    #[test]
    fn unrepresentable_semantics_are_counted_by_the_timeline() {
        use crate::loss::LossKind;
        use oadec_emdf::oamd::{Distance, Element, ExtendedObjectElement, TrimElement};
        let mut oamd = one_update(0, 0);
        if let Element::Object(o) = &mut oamd.elements[0].element {
            o.objects[0][0].render.distance = Distance::Factor(2.0);
        }
        oamd.elements.push(element_md(
            8,
            Element::Trim(TrimElement {
                warp_mode: 3,
                reserved: 0,
                global_trim_mode: 0,
                configs: Vec::new(),
                disable_per_object: None,
            }),
        ));
        oamd.elements.push(element_md(
            14,
            Element::ExtendedObject(ExtendedObjectElement {
                divergence: Some(vec![vec![1.0]]),
                ext_precision: None,
                ..Default::default()
            }),
        ));
        let mut t = Timeline::new(true);
        t.push(&oamd, 0, 0, |_| {}).expect("well formed");
        assert_eq!(t.losses.count(LossKind::DistanceDropped), 1);
        assert_eq!(t.losses.count(LossKind::DivergenceDropped), 1);
        assert_eq!(t.losses.count(LossKind::WarpModeDropped), 1);
        assert_eq!(t.losses.count(LossKind::TrimConfigDropped), 0);
        // the same payload again: the warp mode did not change, the update did
        t.push(&oamd, 1536, 0, |_| {}).expect("well formed");
        assert_eq!(t.losses.count(LossKind::WarpModeDropped), 1);
        assert_eq!(t.losses.count(LossKind::DistanceDropped), 2);
        assert_eq!(
            t.losses.examples(LossKind::DistanceDropped),
            &[(10, 0), (10, 1536)]
        );
    }

    /// The distance is not part of the reduced state, so an update that
    /// changes only the distance is no event and the writers never see it.
    /// It is still an update whose meaning both outputs drop whole: the ledger
    /// counts it when the value appears or changes, and not again when a
    /// later payload merely restates it.
    #[test]
    fn a_distance_only_change_is_counted_once_without_an_event() {
        use crate::loss::LossKind;
        let plain = one_update(0, 0);
        let mut far = one_update(0, 0);
        if let Element::Object(o) = &mut far.elements[0].element {
            o.objects[0][0].render.distance = Distance::Factor(2.0);
        }
        let mut farther = one_update(0, 0);
        if let Element::Object(o) = &mut farther.elements[0].element {
            o.objects[0][0].render.distance = Distance::Factor(3.0);
        }
        let mut t = Timeline::new(false);
        let mut events = 0;
        t.push(&plain, 0, 0, |_| events += 1).expect("well formed");
        assert_eq!(events, 1, "the first update is an event");
        assert_eq!(t.losses.count(LossKind::DistanceDropped), 0);
        t.push(&far, 1536, 0, |_| events += 1).expect("well formed");
        assert_eq!(events, 1, "same position, same gain: no event");
        assert_eq!(t.losses.count(LossKind::DistanceDropped), 1);
        assert_eq!(t.losses.examples(LossKind::DistanceDropped), &[(10, 1536)]);
        t.push(&far, 3072, 0, |_| events += 1).expect("well formed");
        assert_eq!(events, 1);
        assert_eq!(
            t.losses.count(LossKind::DistanceDropped),
            1,
            "a restatement of the same distance is not a new decision"
        );
        t.push(&farther, 4608, 0, |_| events += 1)
            .expect("well formed");
        assert_eq!(events, 1);
        assert_eq!(
            t.losses.count(LossKind::DistanceDropped),
            2,
            "a different distance is"
        );
        assert_eq!(
            t.losses.examples(LossKind::DistanceDropped),
            &[(10, 1536), (10, 4608)]
        );
        assert_eq!(t.losses.count(LossKind::DivergenceDropped), 0);
    }

    /// The same for the divergence of the extended-object element.
    #[test]
    fn a_divergence_only_change_is_counted_once_without_an_event() {
        use crate::loss::LossKind;
        use oadec_emdf::oamd::ExtendedObjectElement;
        let plain = one_update(0, 0);
        let mut split = one_update(0, 0);
        split.elements.push(element_md(
            14,
            Element::ExtendedObject(ExtendedObjectElement {
                divergence: Some(vec![vec![0.5]]),
                ext_precision: None,
                ..Default::default()
            }),
        ));
        let mut t = Timeline::new(false);
        let mut events = 0;
        t.push(&plain, 0, 0, |_| events += 1).expect("well formed");
        t.push(&split, 1536, 0, |_| events += 1)
            .expect("well formed");
        t.push(&split, 3072, 0, |_| events += 1)
            .expect("well formed");
        assert_eq!(events, 1, "the divergence is not in the reduced state");
        assert_eq!(t.losses.count(LossKind::DivergenceDropped), 1);
        assert_eq!(
            t.losses.examples(LossKind::DivergenceDropped),
            &[(10, 1536)]
        );
        assert_eq!(t.losses.count(LossKind::DistanceDropped), 0);
    }

    /// OAMD codes width, depth and height; the model used to keep the first
    /// axis only, which made the collapse invisible to both writers.
    #[test]
    fn three_size_axes_reach_the_state() {
        use oadec_emdf::oamd::Element;
        let mut oamd = one_update(0, 0);
        if let Element::Object(o) = &mut oamd.elements[0].element {
            o.objects[0][0].render.size = [0.2, 0.5, 0.8];
        }
        let mut t = Timeline::new(true);
        let mut seen = Vec::new();
        t.push(&oamd, 0, 0, |e| seen.push(e.state.clone()))
            .expect("well formed");
        let ElementState::Object(s) = &seen[0] else {
            panic!("an object event");
        };
        assert_eq!(s.size, [0.2, 0.5, 0.8]);
        assert_eq!(s.uniform_size(), 0.2, "the width stands for the size");
    }

    /// Table 33 reserves `global_trim_mode` 3. Round 7 (option B) marks it
    /// and counts it as reserved data, payload-wide, once per change, as the
    /// other reserved codes the parser reads on past are counted. The mode
    /// still reads as "not 1" (no trim bypass).
    ///
    /// Payloads: mode 3, mode 3, mode 0, mode 3. Once per change: payload 1
    /// +1 (it appears), 2 +0 (the same), 3 +0 (gone), 4 +1 (back) = 2.
    #[test]
    fn a_reserved_global_trim_mode_is_counted_as_reserved_data_once_per_change() {
        use crate::loss::LossKind;
        use oadec_emdf::oamd::TrimElement;
        let with_mode = |global_trim_mode: u8| {
            let mut oamd = one_update(0, 0);
            oamd.elements.push(element_md(
                2,
                Element::Trim(TrimElement {
                    warp_mode: 1,
                    reserved: 0,
                    global_trim_mode,
                    configs: Vec::new(),
                    disable_per_object: None,
                }),
            ));
            oamd
        };
        let mut t = Timeline::new(false);
        for (k, mode) in [3u8, 3, 0, 3].into_iter().enumerate() {
            t.push(&with_mode(mode), k as u64 * 1536, 0, |_| {})
                .expect("well formed");
        }
        assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 2);
        assert_eq!(
            t.losses.examples(LossKind::ReservedDataDropped),
            &[(0, 0), (0, 4608)]
        );
        // nothing else: warping is what the output reads as, and mode 3
        // carries no configurations
        assert_eq!(t.losses.count(LossKind::WarpModeDropped), 0);
        assert_eq!(t.losses.count(LossKind::TrimConfigDropped), 0);
    }

    /// A payload of the one update, with a trim element when `trim` is given.
    fn with_trim(trim: Option<oadec_emdf::oamd::TrimElement>) -> Oamd {
        let mut oamd = one_update(0, 0);
        if let Some(t) = trim {
            oamd.elements.push(element_md(2, Element::Trim(t)));
        }
        oamd
    }

    /// A trim element of `global_trim_mode` 2 whose one configuration has
    /// the reserved `trim_surround` code 2 (table 36): no value, the code
    /// kept.
    fn reserved_surround_trim() -> oadec_emdf::oamd::TrimElement {
        oadec_emdf::oamd::TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 2,
            configs: vec![oadec_emdf::oamd::TrimConfig {
                surround_reserved: Some(2),
                ..Default::default()
            }],
            disable_per_object: None,
        }
    }

    /// A payload without a trim element leaves the trim in force and its last
    /// value (`Timeline::trim`, KA-2: "no trim element: the last stays"), so
    /// it leaves the reserved codes of that trim too: they are counted when
    /// the set changes, not again when the element comes back unchanged.
    ///
    /// Payloads: trim (surround code 2), none, trim (surround code 2).
    /// Reserved data 1, at payload 1; trim configurations 1, as KA-2.
    #[test]
    fn a_payload_without_a_trim_element_keeps_its_reserved_codes() {
        use crate::loss::LossKind;
        let mut t = Timeline::new(false);
        for (k, trim) in [
            Some(reserved_surround_trim()),
            None,
            Some(reserved_surround_trim()),
        ]
        .into_iter()
        .enumerate()
        {
            t.push(&with_trim(trim), k as u64 * 1536, 0, |_| {})
                .expect("well formed");
        }
        assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 1);
        assert_eq!(t.losses.examples(LossKind::ReservedDataDropped), &[(0, 0)]);
        assert_eq!(t.losses.count(LossKind::TrimConfigDropped), 1);
    }

    /// The same for `global_trim_mode` 3 (table 33): mode 3, none, mode 3 is
    /// counted once. A trim element of another mode is a change (see
    /// `a_reserved_global_trim_mode_is_counted_as_reserved_data_once_per_change`).
    #[test]
    fn a_payload_without_a_trim_element_keeps_its_reserved_mode() {
        use crate::loss::LossKind;
        let mode_3 = || oadec_emdf::oamd::TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 3,
            configs: Vec::new(),
            disable_per_object: None,
        };
        let mut t = Timeline::new(false);
        for (k, trim) in [Some(mode_3()), None, Some(mode_3())]
            .into_iter()
            .enumerate()
        {
            t.push(&with_trim(trim), k as u64 * 1536, 0, |_| {})
                .expect("well formed");
        }
        assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 1);
        assert_eq!(t.losses.examples(LossKind::ReservedDataDropped), &[(0, 0)]);
    }

    /// The extended object element is not kept as the trim is: a payload
    /// without it has no divergence (the timeline reads it as 0, and the next
    /// one carrying a divergence is counted as appearing). Its reserved
    /// `object_div_code` 0 (table 42) is kept the same way, and the same
    /// holds for the round 6 `object_div_mode` 3 set: a payload without the
    /// element is a change of the set.
    ///
    /// Payloads: code 0, no extended element, code 0. Reserved data 2.
    #[test]
    fn a_payload_without_the_extended_element_has_no_reserved_divergence_code() {
        use crate::loss::LossKind;
        use oadec_emdf::oamd::{ExtendedObjectElement, ReservedDivergence};
        let with_code_0 = |code_0: bool| {
            let mut oamd = one_update(0, 0);
            if code_0 {
                oamd.elements.push(element_md(
                    5,
                    Element::ExtendedObject(ExtendedObjectElement {
                        divergence: Some(vec![vec![0.0]]),
                        reserved_divergence_codes: vec![ReservedDivergence {
                            object: 0,
                            block: 0,
                            code: 0,
                        }],
                        ..Default::default()
                    }),
                ));
            }
            oamd
        };
        let mut t = Timeline::new(false);
        for (k, code_0) in [true, false, true].into_iter().enumerate() {
            t.push(&with_code_0(code_0), k as u64 * 1536, 0, |_| {})
                .expect("well formed");
        }
        assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 2);
        assert_eq!(
            t.losses.examples(LossKind::ReservedDataDropped),
            &[(0, 0), (0, 3072)]
        );
    }

    #[test]
    fn positions_convert_to_damf_coordinates() {
        assert_eq!(damf_position([0.0, 0.0, 0.0]), [-1.0, 1.0, 0.0]);
        assert_eq!(damf_position([1.0, 1.0, 1.0]), [1.0, -1.0, 1.0]);
        assert_eq!(damf_position([0.5, 0.5, 0.0]), [0.0, 0.0, 0.0]);
    }
}
