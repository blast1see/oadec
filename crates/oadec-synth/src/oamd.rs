//! An `object_audio_metadata_payload()` written from a model, for tests.
//!
//! The writer is a second, independent reading of ETSI TS 103 420 V1.2.1,
//! clause 5.5 (syntax) and clause 5.6 (semantics). It was written from that
//! text alone, without the parser of this workspace in view, so that a test
//! which writes here and parses there compares two readings of the standard
//! and not one reading with itself. Every field below names the clause or
//! table it comes from.
//!
//! It writes the payload only: no EMDF or Evolution container, no
//! protection word, no TrueHD or E-AC-3 carrier. A payload written here is
//! not a Dolby writing and is never given to a Dolby decoder.
//!
//! The model holds bitstream codes, not decoded values: a gain is the
//! `object_gain_idx` and `object_gain_bits` that carry it, a position the
//! codewords of clause 5.6.1.1. What a code means is the parser's business
//! and the business of the tests that compare the two. Reserved codes can be
//! written on purpose; what the syntax does not allow (a field wider than
//! its bits, a differential position in the first block, an object count
//! the loops do not match) is refused with a [`WriteError`].
//!
//! # Bit order of the flag arrays
//!
//! The standard reads `content_description[]`, `obj_basic_info[]`,
//! `obj_render_info[]`, `trim_balance_presence[]`, `ext_prec_pos_presence[]`
//! and the two bed channel assignment arrays as one field of N bits, and
//! names their elements by index, without saying which element is sent
//! first. The model holds each array as an integer whose bit `i` is element
//! `i`; [`ArrayOrder`] says how it is sent, the same rule for all seven
//! arrays, from one place ([`put_array`]). The default is
//! [`ArrayOrder::ElementZeroFirst`]: the rule round 6 settled on, on a
//! measurement of Dolby-written `ext_prec_pos_presence[]` and by extension
//! for the other arrays (no Dolby anchor for those).
//!
//! Which element of `obj_render_info[]` gates which group follows the
//! syntax of clause 5.5.11 (`[0]` position, `[1]` zone, `[2]` size, `[3]`
//! screen); Table 31 indexes the groups the other way round, a conflict in
//! the standard itself that the round 6 design note sets out.

use crate::bits::BitWriter;

/// The order in which the elements of a flag array are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArrayOrder {
    /// Element 0 is the first bit sent: `array[k]` is bit `N-1-k` of the
    /// field read most significant bit first. The rule round 6 settled on.
    #[default]
    ElementZeroFirst,
    /// Element `N-1` is the first bit sent: the field is the array as an
    /// integer, element `k` of weight `2^k`. The writer's reading at round 6
    /// stop 1, kept to show the parameter does what it says.
    HighestIndexFirst,
}

/// Writes a flag array of `n` elements held as an integer, bit `k` being
/// element `k`, in the given order.
///
/// # Errors
/// A value with a bit set past element `n-1`.
pub fn put_array(
    w: &mut BitWriter,
    n: u32,
    elements: u64,
    order: ArrayOrder,
    what: &str,
) -> Result<()> {
    if n < 64 && elements >> n != 0 {
        return err(format!(
            "{what} = {elements:#b} has an element past {}",
            n - 1
        ));
    }
    let sent = match order {
        ArrayOrder::HighestIndexFirst => elements,
        ArrayOrder::ElementZeroFirst => {
            (0..n).fold(0, |acc, k| acc | (((elements >> k) & 1) << (n - 1 - k)))
        }
    };
    w.put(n, sent);
    Ok(())
}

fn flags(list: &[bool]) -> u64 {
    // list[k] is element k.
    list.iter()
        .enumerate()
        .fold(0, |acc, (k, &f)| acc | (u64::from(f) << k))
}

/// A payload the model could not be written as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteError(pub String);

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WriteError {}

type Result<T> = std::result::Result<T, WriteError>;

fn err<T>(what: impl Into<String>) -> Result<T> {
    Err(WriteError(what.into()))
}

/// Bits that are written as they stand, most significant bit of `data[0]`
/// first: reserved data, additional table data, an element of a reserved id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawBits {
    /// The bits, packed most significant first; bits past `len` are ignored.
    pub data: Vec<u8>,
    /// How many bits of `data` are written.
    pub len: usize,
}

impl RawBits {
    /// Whole bytes.
    #[must_use]
    pub fn bytes(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            len: data.len() * 8,
        }
    }

    /// The low `len` bits of `value`, most significant first.
    ///
    /// # Panics
    /// Panics if `value` does not fit in `len` bits.
    #[must_use]
    pub fn value(len: usize, value: u64) -> Self {
        let mut w = BitWriter::new();
        w.put(len as u32, value);
        Self {
            data: w.into_bytes(),
            len,
        }
    }

    fn write(&self, w: &mut BitWriter) -> Result<()> {
        if self.len > self.data.len() * 8 {
            return err(format!(
                "{} bits asked of {} bytes",
                self.len,
                self.data.len()
            ));
        }
        for i in 0..self.len {
            w.put_bool(self.data[i / 8] >> (7 - i % 8) & 1 == 1);
        }
        Ok(())
    }
}

/// A block whose length in bytes is signalled before it: the data and the
/// zero padding after it together fill `size` bytes (clauses 5.6.4.1,
/// 5.6.4.11 and 5.6.4.14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizedBlock {
    /// `reserved_data()` or `additional_table_data()`.
    pub data: RawBits,
    /// The signalled size in bytes, 1 to 16; `None` writes the smallest that
    /// holds `data`.
    pub size: Option<usize>,
}

/// The whole payload: clause 5.5.2.
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    /// `oa_md_version_bits`, with `oa_md_version_bits_ext` from 3 up: 0 to 10
    /// (clause 5.6.0.1).
    pub version: u8,
    /// `object_count`, 1 to 159: `object_count_bits` + 1, with the 7-bit
    /// extension from 32 objects up (clause 5.6.0.2).
    pub object_count: usize,
    /// `program_assignment()`.
    pub program: Program,
    /// `b_alternate_object_data_present` (clause 5.6.0.3).
    pub alternate_object_data_present: bool,
    /// One `oa_element_md()` each; their number is `oa_element_count_bits`
    /// with its 5-bit extension, 0 to 46 (clause 5.6.0.4).
    pub elements: Vec<ElementMd>,
    /// Zero bytes written after the payload's own padding, which ends on a
    /// byte: a container may give the payload more bytes than its syntax uses.
    pub trailing_zero_bytes: usize,
    /// How many of the first objects are `b_object_in_bed_or_ISF` (clause
    /// 5.6.4.8); `None` counts them from the program assignment, see
    /// [`Program::bed_or_isf_objects`].
    pub bed_or_isf_objects: Option<usize>,
    /// How every flag array of the payload is sent.
    pub array_order: ArrayOrder,
    /// Writes an `object_count` other than the objects the program assignment
    /// describes. Off, the writer refuses such a payload: `object_count` is
    /// "the total number of objects in the bitstream" (clause 5.6.0.2). On,
    /// for tests that want the inconsistency on purpose.
    pub inconsistent_object_count: bool,
}

/// `program_assignment()`: clause 5.5.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// `b_dyn_object_only_program` = 1 (clause 5.6.0.5).
    DynamicOnly {
        /// `b_lfe_present` (clause 5.6.0.6).
        lfe_present: bool,
    },
    /// `b_dyn_object_only_program` = 0.
    Mixed(MixedProgram),
}

/// The fields of a program that is not dynamic objects only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedProgram {
    /// `content_description[]`, bit `k` element `k`: 3 beds, 2 ISF, 1 dynamic
    /// objects, 0 reserved (Table 11a), sent in [`Payload::array_order`]. The
    /// other fields are written only where their element is set.
    pub content_description: u8,
    /// `b_bed_chan_distribute` (clause 5.6.0.8).
    pub bed_chan_distribute: bool,
    /// The bed instances: one writes `b_multiple_bed_instances_present` = 0,
    /// 2 to 9 write it set and `num_bed_instances_bits` = count - 2 (clauses
    /// 5.6.0.9, 5.6.0.10).
    pub beds: Vec<Bed>,
    /// `intermediate_spatial_format_idx`, 0 to 7 (Table 11b; 6 and 7 reserved).
    pub isf_idx: u8,
    /// `num_dynamic_objects`, 1 to 159 (clause 5.6.0.12).
    pub dynamic_objects: usize,
    /// `reserved_data_size_bits`, `reserved_data()` and padding.
    pub reserved: SizedBlock,
}

/// One bed instance of clause 5.5.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bed {
    /// `b_lfe_only` = 1 (clause 5.6.1.1.6).
    LfeOnly,
    /// `bed_channel_assignment[]`, 10 bits as an integer (Table 12: bit 9
    /// L/R, 8 C, 7 LFE, 6 Ls/Rs, 5 Lb/Rb, 4 Tfl/Tfr, 3 Tsl/Tsr, 2 Tbl/Tbr,
    /// 1 Lw/Rw, 0 LFE2).
    Standard(u16),
    /// `nonstd_bed_channel_assignment[]`, 17 bits as an integer (Table 13:
    /// bit 16 L down to bit 0 LFE2).
    NonStandard(u32),
}

/// Channels a pair bit of Table 12 stands for.
const STANDARD_PAIRS: u16 = 0b10_0111_1110;

impl Bed {
    /// The objects this bed holds: its channel labels (Tables 12 and 13).
    #[must_use]
    pub fn objects(self) -> usize {
        match self {
            Bed::LfeOnly => 1,
            Bed::Standard(bits) => {
                (bits.count_ones() + (bits & STANDARD_PAIRS).count_ones()) as usize
            }
            Bed::NonStandard(bits) => bits.count_ones() as usize,
        }
    }
}

/// Objects of each ISF type (Table 11b); reserved types hold none.
pub const ISF_OBJECTS: [usize; 8] = [4, 8, 10, 14, 15, 30, 0, 0];

impl Program {
    /// The objects a program assignment that is not dynamic-only describes:
    /// bed channels, ISF objects and `num_dynamic_objects`, each where its
    /// `content_description[]` element is set. `None` for a dynamic-only
    /// program, which signals no count, and for a reserved ISF type, whose
    /// count Table 11b leaves undefined.
    #[must_use]
    pub fn described_objects(&self) -> Option<usize> {
        let Program::Mixed(m) = self else {
            return None;
        };
        let cd = m.content_description;
        if cd & 0b0100 != 0 && m.isf_idx > 5 {
            return None;
        }
        let mut n = 0;
        if cd & 0b1000 != 0 {
            n += m.beds.iter().map(|b| b.objects()).sum::<usize>();
        }
        if cd & 0b0100 != 0 {
            n += ISF_OBJECTS[usize::from(m.isf_idx)];
        }
        if cd & 0b0010 != 0 {
            n += m.dynamic_objects;
        }
        Some(n)
    }

    /// Objects that are in a bed or are ISF objects, counted as clause
    /// 5.6.4.8 orders them: the bed channels, then the ISF objects.
    ///
    /// Clause 5.6.4.8 does not say whether the LFE of a dynamic-only program
    /// (`b_lfe_present`) is such an object. This writer counts it as one bed
    /// object, the first; [`Payload::bed_or_isf_objects`] overrides.
    #[must_use]
    pub fn bed_or_isf_objects(&self) -> usize {
        match self {
            Program::DynamicOnly { lfe_present } => usize::from(*lfe_present),
            Program::Mixed(m) => {
                let beds = if m.content_description & 0b1000 != 0 {
                    m.beds.iter().map(|b| b.objects()).sum()
                } else {
                    0
                };
                let isf = if m.content_description & 0b0100 != 0 {
                    ISF_OBJECTS[usize::from(m.isf_idx & 7)]
                } else {
                    0
                };
                beds + isf
            }
        }
    }
}

/// How `oa_element_size_bits` is chosen (clause 5.6.4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ElementSize {
    /// The fewest bytes that hold the element.
    #[default]
    Minimal,
    /// This many bytes; the rest is zero padding. Fewer than the element
    /// needs is refused.
    Bytes(usize),
}

/// `oa_element_md()`: clause 5.5.4.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementMd {
    /// `oa_element_id_idx`, 4 bits (Table 26: 1 object, 2 trim, 5 extended
    /// object; the rest reserved). Not tied to `body`, so that a body can be
    /// written under any id.
    pub id: u8,
    /// `alternate_object_data_id_idx`, written when the payload's
    /// `b_alternate_object_data_present` is set (Table 27).
    pub alternate_id: u8,
    /// `b_discard_unknown_element` (clause 5.6.4.5).
    pub discard_unknown: bool,
    /// `oa_element()`.
    pub body: ElementBody,
    /// `oa_element_size`.
    pub size: ElementSize,
}

/// The `oa_element()` an element carries.
#[derive(Debug, Clone, PartialEq)]
pub enum ElementBody {
    /// `object_element()`, clause 5.5.5.
    Object(ObjectElement),
    /// `trim_element()`, clause 5.5.12.
    Trim(TrimElement),
    /// `extended_object_element()`, clause 5.5.13.
    Extended(ExtendedObjectElement),
    /// Bits written as they stand: the body of a reserved id.
    Raw(RawBits),
}

impl ElementBody {
    /// The id of Table 26 that [`ElementMd::new`] writes a body under.
    fn id(&self) -> u8 {
        match self {
            ElementBody::Object(_) => 1,
            ElementBody::Trim(_) => 2,
            ElementBody::Extended(_) => 5,
            ElementBody::Raw(_) => 0,
        }
    }
}

impl ElementMd {
    /// An element of the id Table 26 gives its body, alternate id 0, not
    /// discardable, of minimal size.
    #[must_use]
    pub fn new(body: ElementBody) -> Self {
        Self {
            id: body.id(),
            alternate_id: 0,
            discard_unknown: false,
            body,
            size: ElementSize::Minimal,
        }
    }
}

/// `object_element()`: clause 5.5.5.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectElement {
    /// `md_update_info()`.
    pub timing: Timing,
    /// `b_reserved_data_not_present` = 0 and the 5 reserved bits, or `None`.
    pub reserved: Option<u8>,
    /// `object_data()` of every object, `[object][block]`: as many objects as
    /// the payload's `object_count`, as many blocks as `timing.blocks`.
    pub objects: Vec<Vec<InfoBlock>>,
}

/// `md_update_info()`: clause 5.5.6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    /// `sample_offset_code` and what follows it.
    pub sample_offset: SampleOffset,
    /// One `block_update_info()` each, 1 to 8 (`num_obj_info_blocks_bits`,
    /// clause 5.6.2.4).
    pub blocks: Vec<BlockTiming>,
}

/// `sample_offset_code` (Table 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleOffset {
    /// Code 0: sample offset 0.
    Zero,
    /// Code 1 and `sample_offset_idx`, 0 to 3 (Table 23).
    Idx(u8),
    /// Code 2 and `sample_offset_bits`, 0 to 31 (clause 5.6.2.3).
    Bits(u8),
    /// Code 3, reserved; nothing follows it in the syntax.
    Reserved,
}

/// `block_update_info()`: clause 5.5.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockTiming {
    /// `block_offset_factor_bits`, 6 bits (clause 5.6.2.5).
    pub offset_factor: u8,
    /// `ramp_duration_code` and what follows it.
    pub ramp: Ramp,
}

/// `ramp_duration_code` (Table 24).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ramp {
    /// Codes 0, 1, 2: 0, 512 and 1 536 samples.
    Code(u8),
    /// Code 3, `b_use_ramp_duration_idx` = 1 and `ramp_duration_idx`, 0 to 15
    /// (Table 25).
    Idx(u8),
    /// Code 3, `b_use_ramp_duration_idx` = 0 and `ramp_duration_bits`, 0 to
    /// 2 047 (clause 5.6.2.9).
    Bits(u16),
}

/// `object_info_block(blk)`: clause 5.5.9.
///
/// The two status fields are written only where the syntax reads them: an
/// inactive object implies 0 for both, an active one in block 0 implies 1
/// for basic info, and 1 for render info unless the object is in a bed or is
/// an ISF object, which implies 0. Where the status is implied, the value
/// held here has to equal it; the writer refuses a block that says
/// otherwise, so that a test cannot believe it wrote what it did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoBlock {
    /// `b_object_not_active` (clause 5.6.4.6).
    pub not_active: bool,
    /// `object_basic_info_status_idx`, 0 to 3 (Table 28).
    pub basic_status: u8,
    /// `object_basic_info()`, written for status 1 and 3.
    pub basic: BasicInfo,
    /// `object_render_info_status_idx`, 0 to 3 (Table 29).
    pub render_status: u8,
    /// `object_render_info()`, written for status 1 and 3.
    pub render: RenderInfo,
    /// `b_additional_table_data_exists` and the block that follows.
    pub additional: Option<SizedBlock>,
}

impl InfoBlock {
    /// An active object whose block carries full basic and render info.
    #[must_use]
    pub fn full(basic: BasicInfo, render: RenderInfo) -> Self {
        Self {
            not_active: false,
            basic_status: 1,
            basic,
            render_status: 1,
            render,
            additional: None,
        }
    }

    /// An active bed or ISF object: full basic info, no render info.
    #[must_use]
    pub fn bed(basic: BasicInfo) -> Self {
        Self {
            render_status: 0,
            ..Self::full(basic, RenderInfo::default())
        }
    }

    /// An inactive object (`b_object_not_active` = 1).
    #[must_use]
    pub fn inactive() -> Self {
        Self {
            not_active: true,
            basic_status: 0,
            basic: BasicInfo::default(),
            render_status: 0,
            render: RenderInfo::default(),
            additional: None,
        }
    }
}

/// `object_basic_info()`: clause 5.5.10. A field that is `None` is absent
/// from `obj_basic_info[]`; under status 1 (full update) both are required.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BasicInfo {
    /// `obj_basic_info[1]`: `object_gain_idx` and `object_gain_bits`.
    pub gain: Option<GainCode>,
    /// `obj_basic_info[0]`: `b_default_object_priority` and
    /// `object_priority_bits`.
    pub priority: Option<PriorityCode>,
}

impl BasicInfo {
    /// 0 dB, priority 1: both present.
    pub const UNITY: Self = Self {
        gain: Some(GainCode::ZeroDb),
        priority: Some(PriorityCode::Default),
    };
}

/// `object_gain_idx` (Table 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainCode {
    /// 0: 0 dB.
    ZeroDb,
    /// 1: minus infinity.
    MinusInfinity,
    /// 2 and `object_gain_bits`, 0 to 63 (Table 19).
    Bits(u8),
    /// 3: the gain of the previous object in this block.
    Previous,
}

/// `b_default_object_priority` (clause 5.6.1.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityCode {
    /// Set: priority 1.
    Default,
    /// Clear and `object_priority_bits`, 0 to 31: priority bits / 32.
    Bits(u8),
}

/// `object_render_info()`: clause 5.5.11. A group that is `None` is absent
/// from `obj_render_info[]`; under status 1 all four are required.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderInfo {
    /// The position group (Table 31, index 3).
    pub position: Option<Position>,
    /// `zone_constraints_idx` and `b_enable_elevation` (Table 31, index 2).
    pub zone: Option<Zone>,
    /// The size group (Table 31, index 1).
    pub size: Option<Size>,
    /// The screen group (Table 31, index 0).
    pub screen: Option<Screen>,
    /// `b_object_snap` (clause 5.6.1.5.1), written whenever render info is.
    pub snap: bool,
}

impl RenderInfo {
    /// Every group present with the values Table 29 gives a default block:
    /// centre (31, 31, +0), no distance, no zone constraint with elevation,
    /// size 0, no screen reference.
    pub const CENTRE: Self = Self {
        position: Some(Position {
            coords: Coords::Absolute {
                x: 31,
                y: 31,
                z_positive: true,
                z: 0,
            },
            distance: None,
        }),
        zone: Some(Zone {
            idx: 0,
            elevation: true,
        }),
        size: Some(Size::Zero),
        screen: Some(Screen::Room),
        snap: false,
    };
}

/// The position fields of clause 5.5.11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Absolute or differential codes.
    pub coords: Coords,
    /// `b_object_distance_specified` and what follows; `None` clears it.
    pub distance: Option<Distance>,
}

/// `b_differential_position_specified` (Table 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coords {
    /// `pos3D_X_bits`, `pos3D_Y_bits` (6 bits, 0 to 63), `pos3D_Z_sign_bits`
    /// (set: +1) and `pos3D_Z_bits` (4 bits) (clauses 5.6.1.1.8 to 5.6.1.1.11).
    Absolute {
        /// `pos3D_X_bits`.
        x: u8,
        /// `pos3D_Y_bits`.
        y: u8,
        /// `pos3D_Z_sign_bits` = 1.
        z_positive: bool,
        /// `pos3D_Z_bits`.
        z: u8,
    },
    /// `diff_pos3D_X_bits`, `_Y_`, `_Z_`: 3 bits of two's complement each,
    /// -4 to 3 (clauses 5.6.1.1.12 to 5.6.1.1.14). Not in block 0.
    Differential {
        /// `diff_pos3D_X_bits`.
        dx: i8,
        /// `diff_pos3D_Y_bits`.
        dy: i8,
        /// `diff_pos3D_Z_bits`.
        dz: i8,
    },
}

/// `b_object_at_infinity` (clause 5.6.1.1.16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distance {
    /// Set.
    Infinity,
    /// Clear and `distance_factor_idx`, 0 to 15 (Table 15).
    Factor(u8),
}

/// `zone_constraints_idx` (Table 20, 6 and 7 reserved) and
/// `b_enable_elevation` (Table 21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zone {
    /// `zone_constraints_idx`, 3 bits.
    pub idx: u8,
    /// `b_enable_elevation`.
    pub elevation: bool,
}

/// `object_size_idx` (Table 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// 0: size 0.
    Zero,
    /// 1 and `object_size_bits`, 5 bits.
    Uniform(u8),
    /// 2 and `object_width_bits`, `object_depth_bits`, `object_height_bits`.
    Separate {
        /// `object_width_bits`.
        width: u8,
        /// `object_depth_bits`.
        depth: u8,
        /// `object_height_bits`.
        height: u8,
    },
    /// 3, reserved; nothing follows it in the syntax.
    Reserved,
}

/// `b_object_use_screen_ref` (clause 5.6.1.1.18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Clear.
    Room,
    /// Set, `screen_factor_bits` (3 bits) and `depth_factor_idx` (2 bits).
    Screen {
        /// `screen_factor_bits`.
        factor: u8,
        /// `depth_factor_idx`.
        depth: u8,
    },
}

/// `trim_element()`: clause 5.5.12.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimElement {
    /// `warp_mode`, 2 bits (Table 32).
    pub warp_mode: u8,
    /// The 2 reserved bits after it.
    pub reserved: u8,
    /// `global_trim_mode`, 2 bits (Table 33).
    pub global_trim_mode: u8,
    /// The configurations, written when `global_trim_mode` is 2. The standard
    /// does not define `NUM_TRIM_CONFIGS`; the writer writes as many as are
    /// here.
    pub configs: Vec<TrimConfig>,
    /// `b_disable_trim_per_obj` and one `b_disable_trim` per object.
    pub disable_per_object: Option<Vec<bool>>,
}

/// One trim configuration of clause 5.5.12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimConfig {
    /// `b_default_trim` = 1.
    Default,
    /// `b_default_trim` = 0, `b_disable_trim` = 1.
    Disabled,
    /// Both clear, `trim_balance_presence[]` and what it names (Table 34).
    Custom(TrimValues),
}

/// The trim and balance codes of a custom configuration; `None` is absent
/// from `trim_balance_presence[]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrimValues {
    /// Index 4: `trim_centre`, 4 bits (Table 35).
    pub centre: Option<u8>,
    /// Index 3: `trim_surround`, 4 bits (Table 36).
    pub surround: Option<u8>,
    /// Index 2: `trim_height`, 4 bits (Table 37).
    pub height: Option<u8>,
    /// Index 1: `bal3D_Y_sign_tb_code` (set: towards the back) and
    /// `bal3D_Y_amount_tb`, 4 bits.
    pub top_bottom: Option<(bool, u8)>,
    /// Index 0: `bal3D_Y_sign_lis_code` and `bal3D_Y_amount_lis`.
    pub listener: Option<(bool, u8)>,
}

/// `extended_object_element()`: clause 5.5.13. Each list is
/// `[object][block]` over the objects and blocks of the object element the
/// writer last wrote in this payload (the standard names the loop bounds and
/// `b_obj_not_active` without saying which object element they come from;
/// this is the writer's reading).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtendedObjectElement {
    /// `b_obj_div_block` and the `obj_div_block()` of every object and block.
    pub divergence: Option<Vec<Vec<Divergence>>>,
    /// `b_ext_prec_pos_block` and the `ext_prec_pos_block()` of each.
    pub ext_precision: Option<Vec<Vec<ExtPrecision>>>,
}

/// `obj_div_block()`: clause 5.5.14.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Divergence {
    /// No bits: the object is inactive in this block, or is not dynamic.
    NotCoded,
    /// `b_object_divergence` = 0.
    Off,
    /// Mode 0 and `object_div_table`, 2 bits (Table 41).
    Table(u8),
    /// Mode 1: the previous block's divergence.
    Reuse,
    /// Mode 2 and `object_div_code`, 6 bits (Table 42).
    Code(u8),
    /// Mode 3, reserved, and the `object_div_code` the syntax reads after it.
    Reserved(u8),
}

/// `ext_prec_pos_block()`: clause 5.5.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtPrecision {
    /// No bits: inactive or not dynamic.
    NotCoded,
    /// `b_ext_prec_pos` = 0.
    Off,
    /// `b_ext_prec_pos` = 1, `ext_prec_pos_presence[]` and the 2-bit codes
    /// present (Tables 43 to 46).
    On {
        /// Index 2: `ext_prec_pos3D_X`.
        x: Option<u8>,
        /// Index 1: `ext_prec_pos3D_Y`.
        y: Option<u8>,
        /// Index 0: `ext_prec_pos3D_Z`.
        z: Option<u8>,
    },
}

fn put(w: &mut BitWriter, n: u32, value: u64, what: &str) -> Result<()> {
    if n < 64 && value >> n != 0 {
        return err(format!("{what} = {value} does not fit in {n} bits"));
    }
    w.put(n, value);
    Ok(())
}

/// A count written in `n` bits, the escape value `2^n - 1` followed by
/// `ext` more bits that are added to it (clauses 5.5.2 and 5.5.3).
fn put_extended(w: &mut BitWriter, n: u32, ext: u32, value: u64, what: &str) -> Result<()> {
    let escape = (1u64 << n) - 1;
    if value < escape {
        put(w, n, value, what)
    } else {
        w.put(n, escape);
        put(w, ext, value - escape, what)
    }
}

/// `variable_bits_max(n, max_num_groups)` written: clause 5.5.1.
///
/// Read as printed, the reader takes a first group outside its loop and
/// counts only the groups after a continuation inside it, so with
/// `max_num_groups` = 4 it takes up to five groups and, after the fifth, one
/// more `b_read_more` it does not act on. A value of `k` groups is
/// `sum_{j=1}^{k-1} 2^(n*j)` plus the groups read as one number. This writer
/// follows the text as printed and writes the bit after a fifth group as 0.
///
/// # Errors
/// A value past what five groups of `n` bits hold.
pub fn put_variable_bits(w: &mut BitWriter, n: u32, max_num_groups: u32, value: u64) -> Result<()> {
    let groups_allowed = max_num_groups + 1;
    let mut base = 0u64;
    let mut k = 1;
    loop {
        let room = 1u64 << (n * k);
        if value - base < room {
            break;
        }
        base += room;
        k += 1;
        if k > groups_allowed {
            return err(format!(
                "{value} is past variable_bits_max({n}, {max_num_groups})"
            ));
        }
    }
    let digits = value - base;
    for g in (0..k).rev() {
        w.put(n, (digits >> (n * g)) & ((1 << n) - 1));
        let more = g > 0;
        w.put_bool(more);
    }
    Ok(())
}

/// Everything the loops of an element need from around it.
#[derive(Debug, Clone, Copy)]
struct Context {
    object_count: usize,
    alternate: bool,
    bed_or_isf: usize,
    order: ArrayOrder,
}

/// Which `[object][block]` of the last object element written are not coded
/// in an extended element (inactive, or in a bed or ISF).
#[derive(Debug, Clone, Default)]
struct LastObjects {
    not_coded: Option<Vec<Vec<bool>>>,
}

impl Payload {
    /// A payload of dynamic objects only, no LFE, version 0, no elements.
    #[must_use]
    pub fn dynamic(object_count: usize) -> Self {
        Self {
            version: 0,
            object_count,
            program: Program::DynamicOnly { lfe_present: false },
            alternate_object_data_present: false,
            elements: Vec::new(),
            trailing_zero_bytes: 0,
            bed_or_isf_objects: None,
            array_order: ArrayOrder::ElementZeroFirst,
            inconsistent_object_count: false,
        }
    }

    /// The payload's bytes.
    ///
    /// # Errors
    /// A field wider than its bits, a count outside what its field holds, a
    /// status that differs from the one the syntax implies, loops that do not
    /// match the object count or the blocks of the timing, a differential
    /// position in block 0, or an element larger than the size it is given.
    pub fn write(&self) -> Result<Vec<u8>> {
        let mut w = BitWriter::new();
        if self.version > 10 {
            return err(format!("version {} is past 3 + 7", self.version));
        }
        if self.version < 3 {
            w.put(2, u64::from(self.version));
        } else {
            w.put(2, 3);
            w.put(3, u64::from(self.version - 3));
        }
        if self.object_count == 0 {
            return err("object_count 0: the field holds object_count - 1");
        }
        if let Some(n) = self.program.described_objects()
            && n != self.object_count
            && !self.inconsistent_object_count
        {
            return err(format!(
                "object_count {} where the program assignment describes {n} objects",
                self.object_count
            ));
        }
        put_extended(
            &mut w,
            5,
            7,
            self.object_count as u64 - 1,
            "object_count_bits",
        )?;
        write_program(&mut w, &self.program, self.array_order)?;
        w.put_bool(self.alternate_object_data_present);
        put_extended(
            &mut w,
            4,
            5,
            self.elements.len() as u64,
            "oa_element_count_bits",
        )?;
        let ctx = Context {
            object_count: self.object_count,
            alternate: self.alternate_object_data_present,
            bed_or_isf: self
                .bed_or_isf_objects
                .unwrap_or_else(|| self.program.bed_or_isf_objects()),
            order: self.array_order,
        };
        let mut last = LastObjects::default();
        for (i, e) in self.elements.iter().enumerate() {
            write_element_md(&mut w, e, ctx, &mut last)
                .map_err(|e| WriteError(format!("element {i}: {}", e.0)))?;
        }
        w.align(8);
        for _ in 0..self.trailing_zero_bytes {
            w.put(8, 0);
        }
        Ok(w.into_bytes())
    }
}

fn write_sized(w: &mut BitWriter, block: &SizedBlock, what: &str) -> Result<()> {
    let needed = block.data.len.div_ceil(8).max(1);
    let size = block.size.unwrap_or(needed);
    if !(1..=16).contains(&size) || size < needed {
        return err(format!("{what}: size {size} for {} bits", block.data.len));
    }
    w.put(4, size as u64 - 1);
    block.data.write(w)?;
    // The padding fills the signalled size (clause 5.6.4.14).
    for _ in block.data.len..size * 8 {
        w.put(1, 0);
    }
    Ok(())
}

fn write_program(w: &mut BitWriter, program: &Program, order: ArrayOrder) -> Result<()> {
    match program {
        Program::DynamicOnly { lfe_present } => {
            w.put_bool(true);
            w.put_bool(*lfe_present);
        }
        Program::Mixed(m) => {
            w.put_bool(false);
            put_array(
                w,
                4,
                u64::from(m.content_description),
                order,
                "content_description[]",
            )?;
            if m.content_description & 0b1000 != 0 {
                w.put_bool(m.bed_chan_distribute);
                match m.beds.len() {
                    0 => return err("content_description[3] set with no bed"),
                    1 => w.put_bool(false),
                    n @ 2..=9 => {
                        w.put_bool(true);
                        w.put(3, n as u64 - 2);
                    }
                    n => return err(format!("{n} beds: num_bed_instances_bits holds 2 to 9")),
                }
                for bed in &m.beds {
                    match *bed {
                        Bed::LfeOnly => w.put_bool(true),
                        Bed::Standard(bits) => {
                            w.put_bool(false);
                            w.put_bool(true);
                            put_array(w, 10, u64::from(bits), order, "bed_channel_assignment[]")?;
                        }
                        Bed::NonStandard(bits) => {
                            w.put_bool(false);
                            w.put_bool(false);
                            put_array(
                                w,
                                17,
                                u64::from(bits),
                                order,
                                "nonstd_bed_channel_assignment[]",
                            )?;
                        }
                    }
                }
            }
            if m.content_description & 0b0100 != 0 {
                put(
                    w,
                    3,
                    u64::from(m.isf_idx),
                    "intermediate_spatial_format_idx",
                )?;
            }
            if m.content_description & 0b0010 != 0 {
                if m.dynamic_objects == 0 {
                    return err("num_dynamic_objects 0: the field holds the count - 1");
                }
                put_extended(
                    w,
                    5,
                    7,
                    m.dynamic_objects as u64 - 1,
                    "num_dynamic_objects_bits",
                )?;
            }
            if m.content_description & 0b0001 != 0 {
                write_sized(w, &m.reserved, "reserved_data")?;
            }
        }
    }
    Ok(())
}

fn write_element_md(
    w: &mut BitWriter,
    e: &ElementMd,
    ctx: Context,
    last: &mut LastObjects,
) -> Result<()> {
    put(w, 4, u64::from(e.id), "oa_element_id_idx")?;
    let mut inner = BitWriter::new();
    if ctx.alternate {
        put(
            &mut inner,
            4,
            u64::from(e.alternate_id),
            "alternate_object_data_id_idx",
        )?;
    }
    inner.put_bool(e.discard_unknown);
    match &e.body {
        ElementBody::Object(o) => write_object_element(&mut inner, o, ctx, last)?,
        ElementBody::Trim(t) => write_trim(&mut inner, t, ctx)?,
        ElementBody::Extended(x) => write_extended(&mut inner, x, last, ctx.order)?,
        ElementBody::Raw(r) => r.write(&mut inner)?,
    }
    let needed = inner.len_bits().div_ceil(8);
    let size = match e.size {
        ElementSize::Minimal => needed,
        ElementSize::Bytes(n) if n >= needed && n >= 1 => n,
        ElementSize::Bytes(n) => {
            return err(format!("size {n} bytes for {} bits", inner.len_bits()));
        }
    };
    put_variable_bits(w, 4, 4, size as u64 - 1)?;
    w.append(&inner);
    for _ in inner.len_bits()..size * 8 {
        w.put(1, 0);
    }
    Ok(())
}

fn write_object_element(
    w: &mut BitWriter,
    o: &ObjectElement,
    ctx: Context,
    last: &mut LastObjects,
) -> Result<()> {
    let blocks = o.timing.blocks.len();
    if !(1..=8).contains(&blocks) {
        return err(format!("{blocks} blocks: num_obj_info_blocks holds 1 to 8"));
    }
    match o.timing.sample_offset {
        SampleOffset::Zero => w.put(2, 0),
        SampleOffset::Idx(i) => {
            w.put(2, 1);
            put(w, 2, u64::from(i), "sample_offset_idx")?;
        }
        SampleOffset::Bits(b) => {
            w.put(2, 2);
            put(w, 5, u64::from(b), "sample_offset_bits")?;
        }
        SampleOffset::Reserved => w.put(2, 3),
    }
    w.put(3, blocks as u64 - 1);
    for b in &o.timing.blocks {
        put(w, 6, u64::from(b.offset_factor), "block_offset_factor_bits")?;
        match b.ramp {
            Ramp::Code(c) if c < 3 => w.put(2, u64::from(c)),
            Ramp::Code(c) => return err(format!("ramp_duration_code {c} is not 0 to 2")),
            Ramp::Idx(i) => {
                w.put(2, 3);
                w.put_bool(true);
                put(w, 4, u64::from(i), "ramp_duration_idx")?;
            }
            Ramp::Bits(b) => {
                w.put(2, 3);
                w.put_bool(false);
                put(w, 11, u64::from(b), "ramp_duration_bits")?;
            }
        }
    }
    match o.reserved {
        None => w.put_bool(true),
        Some(r) => {
            w.put_bool(false);
            put(w, 5, u64::from(r), "reserved")?;
        }
    }
    if o.objects.len() != ctx.object_count {
        return err(format!(
            "{} objects for object_count {}",
            o.objects.len(),
            ctx.object_count
        ));
    }
    let mut not_coded = Vec::with_capacity(o.objects.len());
    for (obj, list) in o.objects.iter().enumerate() {
        if list.len() != blocks {
            return err(format!("object {obj}: {} blocks for {blocks}", list.len()));
        }
        let in_bed = obj < ctx.bed_or_isf;
        let mut row = Vec::with_capacity(blocks);
        for (blk, b) in list.iter().enumerate() {
            write_info_block(w, b, blk, in_bed, ctx.order)
                .map_err(|e| WriteError(format!("object {obj} block {blk}: {}", e.0)))?;
            row.push(b.not_active || in_bed);
        }
        not_coded.push(row);
    }
    last.not_coded = Some(not_coded);
    Ok(())
}

fn status_check(held: u8, implied: u8, what: &str) -> Result<()> {
    if held == implied {
        Ok(())
    } else {
        err(format!("{what} {held} where the syntax implies {implied}"))
    }
}

fn write_info_block(
    w: &mut BitWriter,
    b: &InfoBlock,
    blk: usize,
    in_bed: bool,
    order: ArrayOrder,
) -> Result<()> {
    w.put_bool(b.not_active);
    if b.not_active {
        status_check(b.basic_status, 0, "object_basic_info_status_idx")?;
    } else if blk == 0 {
        status_check(b.basic_status, 1, "object_basic_info_status_idx")?;
    } else {
        put(
            w,
            2,
            u64::from(b.basic_status),
            "object_basic_info_status_idx",
        )?;
    }
    if !b.not_active && (b.basic_status == 1 || b.basic_status == 3) {
        write_basic(w, &b.basic, b.basic_status == 1, order)?;
    }
    if b.not_active || in_bed {
        status_check(b.render_status, 0, "object_render_info_status_idx")?;
    } else if blk == 0 {
        status_check(b.render_status, 1, "object_render_info_status_idx")?;
    } else {
        put(
            w,
            2,
            u64::from(b.render_status),
            "object_render_info_status_idx",
        )?;
    }
    if !b.not_active && !in_bed && (b.render_status == 1 || b.render_status == 3) {
        write_render(w, &b.render, b.render_status == 1, blk, order)?;
    }
    match &b.additional {
        None => w.put_bool(false),
        Some(block) => {
            w.put_bool(true);
            write_sized(w, block, "additional_table_data")?;
        }
    }
    Ok(())
}

fn write_basic(w: &mut BitWriter, basic: &BasicInfo, full: bool, order: ArrayOrder) -> Result<()> {
    if full {
        if basic.gain.is_none() || basic.priority.is_none() {
            return err("full basic info with a field absent");
        }
    } else {
        // obj_basic_info[] (Table 30): [0] b_default_object_priority, [1] gain.
        put_array(
            w,
            2,
            flags(&[basic.priority.is_some(), basic.gain.is_some()]),
            order,
            "obj_basic_info[]",
        )?;
    }
    if let Some(g) = basic.gain {
        match g {
            GainCode::ZeroDb => w.put(2, 0),
            GainCode::MinusInfinity => w.put(2, 1),
            GainCode::Bits(b) => {
                w.put(2, 2);
                put(w, 6, u64::from(b), "object_gain_bits")?;
            }
            GainCode::Previous => w.put(2, 3),
        }
    }
    if let Some(p) = basic.priority {
        match p {
            PriorityCode::Default => w.put_bool(true),
            PriorityCode::Bits(b) => {
                w.put_bool(false);
                put(w, 5, u64::from(b), "object_priority_bits")?;
            }
        }
    }
    Ok(())
}

fn write_render(
    w: &mut BitWriter,
    r: &RenderInfo,
    full: bool,
    blk: usize,
    order: ArrayOrder,
) -> Result<()> {
    if full {
        if r.position.is_none() || r.zone.is_none() || r.size.is_none() || r.screen.is_none() {
            return err("full render info with a group absent");
        }
    } else {
        // obj_render_info[] as the syntax of clause 5.5.11 indexes it: [0]
        // position, [1] zone, [2] size, [3] screen (Table 31 has it reversed).
        put_array(
            w,
            4,
            flags(&[
                r.position.is_some(),
                r.zone.is_some(),
                r.size.is_some(),
                r.screen.is_some(),
            ]),
            order,
            "obj_render_info[]",
        )?;
    }
    if let Some(p) = r.position {
        match p.coords {
            Coords::Absolute {
                x,
                y,
                z_positive,
                z,
            } => {
                if blk > 0 {
                    w.put_bool(false);
                }
                put(w, 6, u64::from(x), "pos3D_X_bits")?;
                put(w, 6, u64::from(y), "pos3D_Y_bits")?;
                w.put_bool(z_positive);
                put(w, 4, u64::from(z), "pos3D_Z_bits")?;
            }
            Coords::Differential { dx, dy, dz } => {
                if blk == 0 {
                    return err("a differential position in block 0");
                }
                w.put_bool(true);
                for (d, what) in [
                    (dx, "diff_pos3D_X_bits"),
                    (dy, "diff_pos3D_Y_bits"),
                    (dz, "diff_pos3D_Z_bits"),
                ] {
                    if !(-4..=3).contains(&d) {
                        return err(format!("{what} = {d} is not -4 to 3"));
                    }
                    w.put_signed(3, i64::from(d));
                }
            }
        }
        match p.distance {
            None => w.put_bool(false),
            Some(Distance::Infinity) => {
                w.put_bool(true);
                w.put_bool(true);
            }
            Some(Distance::Factor(f)) => {
                w.put_bool(true);
                w.put_bool(false);
                put(w, 4, u64::from(f), "distance_factor_idx")?;
            }
        }
    }
    if let Some(z) = r.zone {
        put(w, 3, u64::from(z.idx), "zone_constraints_idx")?;
        w.put_bool(z.elevation);
    }
    if let Some(s) = r.size {
        match s {
            Size::Zero => w.put(2, 0),
            Size::Uniform(b) => {
                w.put(2, 1);
                put(w, 5, u64::from(b), "object_size_bits")?;
            }
            Size::Separate {
                width,
                depth,
                height,
            } => {
                w.put(2, 2);
                put(w, 5, u64::from(width), "object_width_bits")?;
                put(w, 5, u64::from(depth), "object_depth_bits")?;
                put(w, 5, u64::from(height), "object_height_bits")?;
            }
            Size::Reserved => w.put(2, 3),
        }
    }
    if let Some(s) = r.screen {
        match s {
            Screen::Room => w.put_bool(false),
            Screen::Screen { factor, depth } => {
                w.put_bool(true);
                put(w, 3, u64::from(factor), "screen_factor_bits")?;
                put(w, 2, u64::from(depth), "depth_factor_idx")?;
            }
        }
    }
    w.put_bool(r.snap);
    Ok(())
}

fn write_trim(w: &mut BitWriter, t: &TrimElement, ctx: Context) -> Result<()> {
    put(w, 2, u64::from(t.warp_mode), "warp_mode")?;
    put(w, 2, u64::from(t.reserved), "reserved")?;
    put(w, 2, u64::from(t.global_trim_mode), "global_trim_mode")?;
    if t.global_trim_mode == 2 {
        for c in &t.configs {
            match c {
                TrimConfig::Default => w.put_bool(true),
                TrimConfig::Disabled => {
                    w.put_bool(false);
                    w.put_bool(true);
                }
                TrimConfig::Custom(v) => {
                    w.put_bool(false);
                    w.put_bool(false);
                    // trim_balance_presence[] (Table 34): [4] centre, [3]
                    // surround, [2] height, [1] top/bottom, [0] listener.
                    put_array(
                        w,
                        5,
                        flags(&[
                            v.listener.is_some(),
                            v.top_bottom.is_some(),
                            v.height.is_some(),
                            v.surround.is_some(),
                            v.centre.is_some(),
                        ]),
                        ctx.order,
                        "trim_balance_presence[]",
                    )?;
                    for (code, what) in [
                        (v.centre, "trim_centre"),
                        (v.surround, "trim_surround"),
                        (v.height, "trim_height"),
                    ] {
                        if let Some(c) = code {
                            put(w, 4, u64::from(c), what)?;
                        }
                    }
                    for (bal, what) in [
                        (v.top_bottom, "bal3D_Y_amount_tb"),
                        (v.listener, "bal3D_Y_amount_lis"),
                    ] {
                        if let Some((back, amount)) = bal {
                            w.put_bool(back);
                            put(w, 4, u64::from(amount), what)?;
                        }
                    }
                }
            }
        }
    } else if !t.configs.is_empty() {
        return err("trim configurations under a global trim mode other than 2");
    }
    match &t.disable_per_object {
        None => w.put_bool(false),
        Some(list) => {
            if list.len() != ctx.object_count {
                return err(format!(
                    "{} per-object flags for object_count {}",
                    list.len(),
                    ctx.object_count
                ));
            }
            w.put_bool(true);
            for &d in list {
                w.put_bool(d);
            }
        }
    }
    Ok(())
}

/// Checks a `[object][block]` list against the last object element, if any:
/// an entry is not coded exactly where that element made the object inactive
/// or not dynamic.
fn shape<T>(
    list: &[Vec<T>],
    last: &LastObjects,
    not_coded: impl Fn(&T) -> bool,
    what: &str,
) -> Result<()> {
    let Some(expected) = &last.not_coded else {
        return Ok(());
    };
    if list.len() != expected.len() {
        return err(format!(
            "{what}: {} objects for {}",
            list.len(),
            expected.len()
        ));
    }
    for (obj, (row, exp)) in list.iter().zip(expected).enumerate() {
        if row.len() != exp.len() {
            return err(format!(
                "{what}: object {obj} has {} blocks for {}",
                row.len(),
                exp.len()
            ));
        }
        for (blk, (entry, &skip)) in row.iter().zip(exp).enumerate() {
            if not_coded(entry) != skip {
                return err(format!(
                    "{what}: object {obj} block {blk} is {} where the object element makes it {}",
                    if skip { "coded" } else { "not coded" },
                    if skip { "not coded" } else { "coded" }
                ));
            }
        }
    }
    Ok(())
}

fn write_extended(
    w: &mut BitWriter,
    x: &ExtendedObjectElement,
    last: &LastObjects,
    order: ArrayOrder,
) -> Result<()> {
    match &x.divergence {
        None => w.put_bool(false),
        Some(list) => {
            shape(list, last, |d| *d == Divergence::NotCoded, "obj_div_block")?;
            w.put_bool(true);
            for d in list.iter().flatten() {
                match *d {
                    Divergence::NotCoded => {}
                    Divergence::Off => w.put_bool(false),
                    Divergence::Table(t) => {
                        w.put_bool(true);
                        w.put(2, 0);
                        put(w, 2, u64::from(t), "object_div_table")?;
                    }
                    Divergence::Reuse => {
                        w.put_bool(true);
                        w.put(2, 1);
                    }
                    Divergence::Code(c) => {
                        w.put_bool(true);
                        w.put(2, 2);
                        put(w, 6, u64::from(c), "object_div_code")?;
                    }
                    Divergence::Reserved(c) => {
                        w.put_bool(true);
                        w.put(2, 3);
                        put(w, 6, u64::from(c), "object_div_code")?;
                    }
                }
            }
        }
    }
    match &x.ext_precision {
        None => w.put_bool(false),
        Some(list) => {
            shape(
                list,
                last,
                |e| *e == ExtPrecision::NotCoded,
                "ext_prec_pos_block",
            )?;
            w.put_bool(true);
            for e in list.iter().flatten() {
                match *e {
                    ExtPrecision::NotCoded => {}
                    ExtPrecision::Off => w.put_bool(false),
                    ExtPrecision::On { x, y, z } => {
                        w.put_bool(true);
                        // ext_prec_pos_presence[] (Table 43): [2] X, [1] Y, [0] Z.
                        put_array(
                            w,
                            3,
                            flags(&[z.is_some(), y.is_some(), x.is_some()]),
                            order,
                            "ext_prec_pos_presence[]",
                        )?;
                        for (code, what) in [
                            (x, "ext_prec_pos3D_X"),
                            (y, "ext_prec_pos3D_Y"),
                            (z, "ext_prec_pos3D_Z"),
                        ] {
                            if let Some(c) = code {
                                put(w, 2, u64::from(c), what)?;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varbits(value: u64) -> (Vec<u8>, usize) {
        let mut w = BitWriter::new();
        put_variable_bits(&mut w, 4, 4, value).unwrap();
        let n = w.len_bits();
        (w.into_bytes(), n)
    }

    #[test]
    fn variable_bits_groups_follow_clause_5_5_1() {
        // One group: 0110 0.
        assert_eq!(varbits(6), (vec![0b0110_0000], 5));
        // Two groups: 16 + 0x04 -> 0000 1 0100 0.
        assert_eq!(varbits(20), (vec![0b0000_1010, 0b0000_0000], 10));
        // The first value of three groups is 16 + 256.
        assert_eq!(varbits(272).1, 15);
        assert_eq!(varbits(271).1, 10);
        // Five groups, and the bit after the fifth, as the text is printed.
        assert_eq!(varbits(4368 + 65536).1, 25);
        assert!(put_variable_bits(&mut BitWriter::new(), 4, 4, 4368 + 65536 + (1 << 20)).is_err());
    }

    #[test]
    fn standard_bed_counts_pairs_twice() {
        assert_eq!(Bed::Standard(0b11_1100_0000).objects(), 6);
        assert_eq!(Bed::Standard(0b11_1111_1111).objects(), 17);
        assert_eq!(Bed::NonStandard(0x1_FFFF).objects(), 17);
    }
}

/// Known-answer payloads, worked out by hand from clause 5.5 before the
/// writer ran: each is the model it was written from and the bytes the
/// standard gives it. The bit-by-bit derivation of every one stands in the
/// round 6 vector table; one test holds the writer to the bytes, another
/// holds the parser to the values.
pub mod vectors {
    use super::{
        ArrayOrder, BasicInfo, Bed, BlockTiming, Coords, Distance, Divergence, ElementBody,
        ElementMd, ElementSize, ExtPrecision, ExtendedObjectElement, GainCode, InfoBlock,
        MixedProgram, ObjectElement, Payload, Position, PriorityCode, Program, Ramp, RawBits,
        RenderInfo, SampleOffset, Screen, Size, SizedBlock, Timing, TrimConfig, TrimElement,
        TrimValues, Zone,
    };

    /// One known-answer payload.
    #[derive(Debug, Clone, Copy)]
    pub struct Vector {
        /// A short name: `v1` and on.
        pub name: &'static str,
        /// What the vector exercises.
        pub what: &'static str,
        /// The bytes worked out by hand.
        pub bytes: &'static [u8],
        /// The model the bytes were worked out from.
        pub payload: fn() -> Payload,
    }

    fn one_block(objects: Vec<InfoBlock>, ramp: Ramp) -> ObjectElement {
        ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp,
                }],
            },
            reserved: None,
            objects: objects.into_iter().map(|b| vec![b]).collect(),
        }
    }

    fn render(x: u8, y: u8, z_positive: bool, z: u8) -> RenderInfo {
        RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x,
                    y,
                    z_positive,
                    z,
                },
                distance: None,
            }),
            zone: Some(Zone {
                idx: 0,
                elevation: true,
            }),
            size: Some(Size::Zero),
            screen: Some(Screen::Room),
            snap: false,
        }
    }

    fn mixed(content_description: u8) -> MixedProgram {
        MixedProgram {
            content_description,
            bed_chan_distribute: false,
            beds: Vec::new(),
            isf_idx: 0,
            dynamic_objects: 1,
            reserved: SizedBlock {
                data: RawBits::default(),
                size: None,
            },
        }
    }

    fn v1() -> Payload {
        Payload::dynamic(1)
    }

    fn v2() -> Payload {
        Payload {
            version: 5,
            program: Program::DynamicOnly { lfe_present: true },
            ..Payload::dynamic(40)
        }
    }

    fn v3() -> Payload {
        Payload {
            program: Program::Mixed(MixedProgram {
                beds: vec![Bed::Standard(0b11_1100_0000)],
                dynamic_objects: 2,
                ..mixed(0b1010)
            }),
            ..Payload::dynamic(8)
        }
    }

    fn v4() -> Payload {
        Payload {
            program: Program::Mixed(MixedProgram {
                bed_chan_distribute: true,
                beds: vec![Bed::LfeOnly, Bed::NonStandard((1 << 16) | (1 << 8))],
                ..mixed(0b1100)
            }),
            ..Payload::dynamic(7)
        }
    }

    fn v5() -> Payload {
        let basic = BasicInfo {
            gain: Some(GainCode::ZeroDb),
            priority: Some(PriorityCode::Bits(16)),
        };
        let o = one_block(
            vec![InfoBlock::full(basic, render(31, 62, true, 15))],
            Ramp::Code(1),
        );
        Payload {
            elements: vec![ElementMd::new(ElementBody::Object(o))],
            ..Payload::dynamic(1)
        }
    }

    fn v6() -> Payload {
        let blk0 = InfoBlock {
            additional: Some(SizedBlock {
                data: RawBits::value(3, 0b101),
                size: Some(1),
            }),
            ..InfoBlock::full(
                BasicInfo {
                    gain: Some(GainCode::Bits(20)),
                    priority: Some(PriorityCode::Default),
                },
                RenderInfo {
                    position: Some(Position {
                        coords: Coords::Absolute {
                            x: 0,
                            y: 0,
                            z_positive: false,
                            z: 3,
                        },
                        distance: Some(Distance::Factor(5)),
                    }),
                    zone: Some(Zone {
                        idx: 2,
                        elevation: false,
                    }),
                    size: Some(Size::Uniform(31)),
                    screen: Some(Screen::Screen {
                        factor: 7,
                        depth: 1,
                    }),
                    snap: true,
                },
            )
        };
        let blk1 = InfoBlock {
            not_active: false,
            basic_status: 3,
            basic: BasicInfo {
                gain: Some(GainCode::MinusInfinity),
                priority: None,
            },
            render_status: 2,
            render: RenderInfo::default(),
            additional: None,
        };
        let blk2 = InfoBlock {
            not_active: false,
            basic_status: 2,
            basic: BasicInfo::default(),
            render_status: 3,
            render: RenderInfo {
                position: Some(Position {
                    coords: Coords::Differential {
                        dx: 1,
                        dy: -1,
                        dz: -4,
                    },
                    distance: None,
                }),
                ..RenderInfo::default()
            },
            additional: None,
        };
        let block = |offset_factor, ramp| BlockTiming {
            offset_factor,
            ramp,
        };
        let o = ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Idx(2),
                blocks: vec![
                    block(0, Ramp::Idx(3)),
                    block(10, Ramp::Bits(1000)),
                    block(20, Ramp::Code(0)),
                    block(30, Ramp::Code(2)),
                ],
            },
            reserved: Some(0b10101),
            objects: vec![vec![blk0, blk1, blk2, InfoBlock::inactive()]],
        };
        Payload {
            elements: vec![ElementMd::new(ElementBody::Object(o))],
            ..Payload::dynamic(1)
        }
    }

    fn v7a() -> Payload {
        let t = TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 0,
            configs: Vec::new(),
            disable_per_object: Some(vec![false, true]),
        };
        Payload {
            elements: vec![ElementMd::new(ElementBody::Trim(t))],
            ..Payload::dynamic(2)
        }
    }

    fn v7b() -> Payload {
        let mut configs = vec![
            TrimConfig::Default,
            TrimConfig::Disabled,
            TrimConfig::Custom(TrimValues {
                centre: Some(0),
                surround: Some(4),
                height: Some(15),
                top_bottom: Some((true, 3)),
                listener: Some((false, 15)),
            }),
            TrimConfig::Custom(TrimValues::default()),
        ];
        configs.extend([TrimConfig::Default; 5]);
        let t = TrimElement {
            warp_mode: 0,
            reserved: 3,
            global_trim_mode: 2,
            configs,
            disable_per_object: None,
        };
        Payload {
            elements: vec![ElementMd::new(ElementBody::Trim(t))],
            ..Payload::dynamic(1)
        }
    }

    fn v8() -> Payload {
        let o = one_block(
            vec![
                InfoBlock::bed(BasicInfo::UNITY),
                InfoBlock::full(BasicInfo::UNITY, render(0, 0, true, 0)),
                InfoBlock::full(BasicInfo::UNITY, render(0, 0, true, 0)),
            ],
            Ramp::Code(0),
        );
        let x = ExtendedObjectElement {
            divergence: Some(vec![
                vec![Divergence::NotCoded],
                vec![Divergence::Code(26)],
                vec![Divergence::Table(1)],
            ]),
            ext_precision: Some(vec![
                vec![ExtPrecision::NotCoded],
                vec![ExtPrecision::On {
                    x: Some(2),
                    y: None,
                    z: Some(3),
                }],
                vec![ExtPrecision::Off],
            ]),
        };
        Payload {
            program: Program::Mixed(MixedProgram {
                beds: vec![Bed::LfeOnly],
                dynamic_objects: 2,
                ..mixed(0b1010)
            }),
            elements: vec![
                ElementMd::new(ElementBody::Object(o)),
                ElementMd::new(ElementBody::Extended(x)),
            ],
            ..Payload::dynamic(3)
        }
    }

    fn v9() -> Payload {
        Payload {
            program: Program::Mixed(MixedProgram {
                reserved: SizedBlock {
                    data: RawBits::value(3, 0b101),
                    size: Some(1),
                },
                ..mixed(0b0011)
            }),
            alternate_object_data_present: true,
            elements: vec![ElementMd {
                id: 3,
                alternate_id: 7,
                discard_unknown: true,
                body: ElementBody::Raw(RawBits::value(6, 0b11_0011)),
                size: ElementSize::Bytes(2),
            }],
            trailing_zero_bytes: 1,
            ..Payload::dynamic(1)
        }
    }

    fn v10() -> Payload {
        let obj0 = InfoBlock::full(
            BasicInfo {
                gain: Some(GainCode::Previous),
                priority: Some(PriorityCode::Bits(31)),
            },
            RenderInfo {
                position: Some(Position {
                    coords: Coords::Absolute {
                        x: 62,
                        y: 0,
                        z_positive: false,
                        z: 15,
                    },
                    distance: Some(Distance::Infinity),
                }),
                zone: Some(Zone {
                    idx: 7,
                    elevation: false,
                }),
                size: Some(Size::Separate {
                    width: 1,
                    depth: 2,
                    height: 31,
                }),
                screen: Some(Screen::Room),
                snap: false,
            },
        );
        let obj1 = InfoBlock::full(
            BasicInfo {
                gain: Some(GainCode::Previous),
                priority: Some(PriorityCode::Default),
            },
            RenderInfo {
                size: Some(Size::Reserved),
                snap: true,
                ..render(0, 0, true, 0)
            },
        );
        let o = ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Bits(31),
                blocks: vec![BlockTiming {
                    offset_factor: 63,
                    ramp: Ramp::Code(2),
                }],
            },
            reserved: None,
            objects: vec![vec![obj0], vec![obj1]],
        };
        let x = ExtendedObjectElement {
            divergence: Some(vec![vec![Divergence::Reuse], vec![Divergence::Reserved(5)]]),
            ext_precision: Some(vec![
                vec![ExtPrecision::Off],
                vec![ExtPrecision::On {
                    x: None,
                    y: None,
                    z: None,
                }],
            ]),
        };
        Payload {
            elements: vec![
                ElementMd::new(ElementBody::Object(o)),
                ElementMd::new(ElementBody::Extended(x)),
            ],
            ..Payload::dynamic(2)
        }
    }

    /// `v10` with its reserved codes replaced: zone 5, size idx 0 for the
    /// second object, divergence mode 2.
    fn v11() -> Payload {
        let mut p = v10();
        if let ElementBody::Object(o) = &mut p.elements[0].body {
            if let Some(z) = o.objects[0][0].render.zone.as_mut() {
                z.idx = 5;
            }
            o.objects[1][0].render.size = Some(Size::Zero);
        }
        if let ElementBody::Extended(ExtendedObjectElement {
            divergence: Some(d),
            ..
        }) = &mut p.elements[1].body
        {
            d[1][0] = Divergence::Code(5);
        }
        p
    }

    /// `v3` sent with the highest element first.
    fn v3a() -> Payload {
        Payload {
            array_order: ArrayOrder::HighestIndexFirst,
            ..v3()
        }
    }

    /// `v4` sent with the highest element first.
    fn v4a() -> Payload {
        Payload {
            array_order: ArrayOrder::HighestIndexFirst,
            ..v4()
        }
    }

    /// One custom trim configuration with only `trim_centre` present.
    fn v12() -> Payload {
        let mut configs = vec![TrimConfig::Custom(TrimValues {
            centre: Some(2),
            ..TrimValues::default()
        })];
        configs.extend([TrimConfig::Default; 8]);
        let t = TrimElement {
            warp_mode: 0,
            reserved: 0,
            global_trim_mode: 2,
            configs,
            disable_per_object: None,
        };
        Payload {
            elements: vec![ElementMd::new(ElementBody::Trim(t))],
            ..Payload::dynamic(1)
        }
    }

    /// One dynamic object, one block, and its extended precision with only X.
    fn v13() -> Payload {
        let o = one_block(
            vec![InfoBlock::full(BasicInfo::UNITY, render(0, 0, true, 0))],
            Ramp::Code(0),
        );
        let x = ExtendedObjectElement {
            divergence: None,
            ext_precision: Some(vec![vec![ExtPrecision::On {
                x: Some(1),
                y: None,
                z: None,
            }]]),
        };
        Payload {
            elements: vec![
                ElementMd::new(ElementBody::Object(o)),
                ElementMd::new(ElementBody::Extended(x)),
            ],
            ..Payload::dynamic(1)
        }
    }

    /// One object, two blocks: a full block 0, then block 1 as given.
    fn two_blocks(second: InfoBlock) -> Payload {
        let first = InfoBlock::full(BasicInfo::UNITY, render(0, 0, true, 0));
        let block = BlockTiming {
            offset_factor: 0,
            ramp: Ramp::Code(0),
        };
        let o = ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![block, block],
            },
            reserved: None,
            objects: vec![vec![first, second]],
        };
        Payload {
            elements: vec![ElementMd::new(ElementBody::Object(o))],
            ..Payload::dynamic(1)
        }
    }

    /// Block 1: mixed basic info with only the gain.
    fn v14() -> Payload {
        two_blocks(InfoBlock {
            not_active: false,
            basic_status: 3,
            basic: BasicInfo {
                gain: Some(GainCode::MinusInfinity),
                priority: None,
            },
            render_status: 2,
            render: RenderInfo::default(),
            additional: None,
        })
    }

    /// Block 1: mixed basic info with only the priority.
    fn v15() -> Payload {
        two_blocks(InfoBlock {
            not_active: false,
            basic_status: 3,
            basic: BasicInfo {
                gain: None,
                priority: Some(PriorityCode::Bits(3)),
            },
            render_status: 2,
            render: RenderInfo::default(),
            additional: None,
        })
    }

    /// Block 1: mixed render info with only the position.
    fn v16() -> Payload {
        two_blocks(InfoBlock {
            not_active: false,
            basic_status: 2,
            basic: BasicInfo::default(),
            render_status: 3,
            render: RenderInfo {
                position: Some(Position {
                    coords: Coords::Absolute {
                        x: 62,
                        y: 1,
                        z_positive: false,
                        z: 1,
                    },
                    distance: None,
                }),
                ..RenderInfo::default()
            },
            additional: None,
        })
    }

    /// The known-answer payloads.
    pub const VECTORS: &[Vector] = &[
        Vector {
            name: "v1",
            what: "smallest payload: dynamic-only program, one object, no element",
            bytes: &[0x01, 0x00],
            payload: v1,
        },
        Vector {
            name: "v2",
            what: "version and object count through their extensions, LFE present",
            bytes: &[0xD7, 0xC4, 0x60],
            payload: v2,
        },
        Vector {
            name: "v3",
            what: "one standard 5.1 bed and two dynamic objects",
            bytes: &[0x0E, 0x51, 0x03, 0xC2, 0x00],
            payload: v3,
        },
        Vector {
            name: "v4",
            what: "two beds (LFE only; non-standard L and Tfl), distribute, ISF 0",
            bytes: &[0x0C, 0x3C, 0x40, 0x08, 0x08, 0x00],
            payload: v4,
        },
        Vector {
            name: "v5",
            what: "object element: one object, one block, full update",
            bytes: &[0x01, 0x04, 0x58, 0x00, 0x0C, 0x20, 0xFF, 0xDF, 0x08, 0x00],
            payload: v5,
        },
        Vector {
            name: "v6",
            what: "four blocks of status 01/11/10/00, differential position, timing codes, \
                   additional table data",
            bytes: &[
                0x01, 0x04, 0x42, 0x83, 0x30, 0x39, 0x95, 0x9F, 0x42, 0x83, 0xD2, 0xA9, 0x48, 0x00,
                0x0E, 0x54, 0x7F, 0xEE, 0x14, 0x0D, 0x62, 0xE2, 0x7C, 0x10, 0x00,
            ],
            payload: v6,
        },
        Vector {
            name: "v7a",
            what: "trim element: global mode 0, per-object disable",
            bytes: &[0x03, 0x04, 0x84, 0x42, 0x80],
            payload: v7a,
        },
        Vector {
            name: "v7b",
            what: "trim element: custom mode, nine configurations, reserved bits set",
            bytes: &[0x01, 0x04, 0x98, 0x3A, 0x9F, 0x04, 0xF9, 0xBC, 0x07, 0xC0],
            payload: v7b,
        },
        Vector {
            name: "v8",
            what: "LFE bed and two dynamic objects; extended element: divergence code and \
                   table, extended precision",
            bytes: &[
                0x04, 0x52, 0x11, 0x0D, 0x00, 0x00, 0x88, 0x40, 0x02, 0x01, 0x00, 0x80, 0x04, 0x02,
                0x00, 0x14, 0xCE, 0x6A, 0x3D, 0xB0, 0x00,
            ],
            payload: v8,
        },
        Vector {
            name: "v9",
            what: "reserved program data, alternate id, reserved element id, oversize element, \
                   trailing byte",
            bytes: &[0x00, 0xC0, 0x05, 0x04, 0x4C, 0x4F, 0xCC, 0x00, 0x00],
            payload: v9,
        },
        Vector {
            name: "v10",
            what: "sample offset bits, gain idx 3, size idx 2 and 3, infinity, reserved zone, \
                   divergence reuse and mode 3",
            bytes: &[
                0x03, 0x08, 0x70, 0xBE, 0x3F, 0xAD, 0xFF, 0x80, 0x7F, 0xD0, 0x45, 0xF0, 0xE0, 0x01,
                0x00, 0xE8, 0xA4, 0x6F, 0x16, 0x80,
            ],
            payload: v10,
        },
        Vector {
            name: "v11",
            what: "v10 without reserved codes: zone 5, size idx 0, divergence code 5",
            bytes: &[
                0x03, 0x08, 0x70, 0xBE, 0x3F, 0xAD, 0xFF, 0x80, 0x7F, 0x50, 0x45, 0xF0, 0xE0, 0x01,
                0x00, 0x88, 0xA4, 0x6E, 0x16, 0x80,
            ],
            payload: v11,
        },
        Vector {
            name: "v12",
            what: "trim_balance_presence[] with only trim_centre (element 4)",
            bytes: &[0x01, 0x04, 0x8C, 0x08, 0x09, 0x7F, 0x80],
            payload: v12,
        },
        Vector {
            name: "v13",
            what: "ext_prec_pos_presence[] with only X (element 2)",
            bytes: &[
                0x01, 0x08, 0x54, 0x00, 0x04, 0x40, 0x02, 0x01, 0x00, 0xA2, 0x32, 0x80,
            ],
            payload: v13,
        },
        Vector {
            name: "v14",
            what: "obj_basic_info[] with only the gain (element 1)",
            bytes: &[
                0x01, 0x04, 0x5C, 0x08, 0x00, 0x04, 0x40, 0x02, 0x01, 0x03, 0x58,
            ],
            payload: v14,
        },
        Vector {
            name: "v15",
            what: "obj_basic_info[] with only the priority (element 0)",
            bytes: &[
                0x01, 0x04, 0x60, 0x08, 0x00, 0x04, 0x40, 0x02, 0x01, 0x03, 0x83, 0x80,
            ],
            payload: v15,
        },
        Vector {
            name: "v16",
            what: "obj_render_info[] with only the position (element 0)",
            bytes: &[
                0x01, 0x04, 0x68, 0x08, 0x00, 0x04, 0x40, 0x02, 0x01, 0x02, 0xE1, 0xF0, 0x21, 0x00,
            ],
            payload: v16,
        },
        Vector {
            name: "v3a",
            what: "v3 sent with the highest element first (ArrayOrder::HighestIndexFirst)",
            bytes: &[0x0E, 0xA1, 0xF0, 0x02, 0x00],
            payload: v3a,
        },
        Vector {
            name: "v4a",
            what: "v4 sent with the highest element first (ArrayOrder::HighestIndexFirst)",
            bytes: &[0x0C, 0xCC, 0x48, 0x08, 0x00, 0x00],
            payload: v4a,
        },
    ];
}
