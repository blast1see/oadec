//! Object Audio Metadata (OAMD): the payload carried as id 11 in Evolution and
//! EMDF containers (ETSI TS 103 420 V1.2.1 clause 5.5, semantics in clause 5.6).
//!
//! Flag arrays such as `content_description[]` are transmitted starting with
//! element 0, so element `k` of an `n`-bit array is bit `n - 1 - k` of the
//! value read as an unsigned integer. In `obj_render_info[]`, the syntax
//! indices are bit numbers, starting with position at bit 0.
//!
//! Values are resolved as far as the payload allows: gains in dB, positions as
//! standard-precision codes (extended precision from the extended object element
//! is applied by the caller through [`RenderInfo::position`]), reuse statuses
//! against the previous update block of the same object in the same payload
//! (block 0 always carries a full update, so no state crosses payloads).

use std::collections::BTreeMap;

use oadec_bits::{BitError, BitReader};
use thiserror::Error;

/// Errors of the OAMD parser.
#[derive(Debug, Error)]
pub enum OamdError {
    /// The payload ran out of bits.
    #[error("OAMD payload truncated: {0}")]
    Bits(#[from] BitError),
    /// The syntax or a size field was violated.
    #[error("malformed OAMD: {0}")]
    Malformed(String),
}

/// Result alias of this module.
pub type Result<T> = core::result::Result<T, OamdError>;

fn malformed<T>(what: impl Into<String>) -> Result<T> {
    Err(OamdError::Malformed(what.into()))
}

/// Element ids of table 26.
pub const ELEMENT_OBJECT: u8 = 1;
/// Element id of the trim element.
pub const ELEMENT_TRIM: u8 = 2;
/// Element id of the extended object element (divergence, extended precision).
pub const ELEMENT_EXTENDED_OBJECT: u8 = 5;

/// Trim configurations coded by a trim element (2.0 … 7.1.4).
pub const TRIM_CONFIGS: usize = 9;

/// Objects of each intermediate spatial format (table 11b); 6 and 7 are reserved.
pub const ISF_OBJECTS: [Option<usize>; 8] = [
    Some(4),
    Some(8),
    Some(10),
    Some(14),
    Some(15),
    Some(30),
    None,
    None,
];

/// Channels of the middle, upper, lower and zenith rings of each
/// intermediate spatial format (table 11b, "SR" notation: `SR7.5.3.0` is
/// seven, five, three and none); 6 and 7 are reserved. The objects of a
/// format are its rings in that order, MULZ, each numbered from 1.
pub const ISF_RINGS: [Option<[u8; 4]>; 8] = [
    Some([3, 1, 0, 0]),
    Some([5, 3, 0, 0]),
    Some([7, 3, 0, 0]),
    Some([9, 5, 0, 0]),
    Some([7, 5, 3, 0]),
    Some([15, 9, 5, 1]),
    None,
    None,
];

/// The names of the objects of intermediate spatial format `index` in MULZ
/// order (`M1` … `Z1`, table 11b), or `None` for a reserved index.
#[must_use]
pub fn isf_object_names(index: u8) -> Option<Vec<String>> {
    let rings = ISF_RINGS[usize::from(index & 7)]?;
    let mut names = Vec::new();
    for (ring, count) in ["M", "U", "L", "Z"].iter().zip(rings) {
        for k in 1..=count {
            names.push(format!("{ring}{k}"));
        }
    }
    Some(names)
}

/// `distance_factor` of table 15.
pub const DISTANCE_FACTOR: [f32; 16] = [
    1.1, 1.3, 1.6, 2.0, 2.5, 3.2, 4.0, 5.0, 6.3, 7.9, 10.0, 12.6, 15.8, 20.0, 25.1, 50.1,
];

/// `depth_factor` of table 16.
pub const DEPTH_FACTOR: [f32; 4] = [0.25, 0.5, 1.0, 2.0];

/// `sample_offset` of table 23.
pub const SAMPLE_OFFSET: [u16; 4] = [8, 16, 18, 24];

/// `ramp_duration` of table 25.
pub const RAMP_DURATION: [u16; 16] = [
    32, 64, 128, 256, 320, 480, 1000, 1001, 1024, 1600, 1601, 1602, 1920, 2000, 2002, 2048,
];

/// Trim values in dB of tables 35–37 (indices 0–3 are reserved for surround and
/// height). The published text gives −16 dB for code 14, which measures
/// −15 dB on the reference player. Code 15 is the published −36 dB, which the
/// player applies as a surround and a height trim; as a centre trim it has not
/// been measured.
pub const TRIM_DB: [f32; 16] = [
    6.0, 3.0, 1.5, 0.75, -0.75, -1.5, -3.0, -4.5, -6.0, -7.5, -9.0, -10.5, -12.0, -13.5, -15.0,
    -36.0,
];

/// `object_divergence` of table 41.
pub const DIVERGENCE_TABLE: [f32; 4] = [0.500_755, 0.608_529, 0.704_833, 1.0];

/// `object_divergence` of table 42 (index 0 is reserved and reads as 0).
#[rustfmt::skip]
pub const DIVERGENCE_CODE: [f32; 64] = [
    0.0,      0.0,      0.004026, 0.00716,  0.012731, 0.020173, 0.028485, 0.04021,
    0.050582, 0.063601, 0.079914, 0.100299, 0.125666, 0.140532, 0.157027, 0.175282,
    0.195417, 0.217536, 0.241718, 0.268002, 0.296377, 0.326766, 0.359017, 0.392895,
    0.428081, 0.464184, 0.500755, 0.537316, 0.573389, 0.608529, 0.642346, 0.674524,
    0.704833, 0.733123, 0.75932,  0.783416, 0.805451, 0.825506, 0.843686, 0.860112,
    0.874914, 0.888222, 0.900168, 0.910875, 0.920461, 0.929035, 0.936698, 0.943544,
    0.949656, 0.955112, 0.95998,  0.964322, 0.968195, 0.974729, 0.979923, 0.98405,
    0.98733,  0.989935, 0.992874, 0.994955, 0.996817, 0.99821,  0.998993, 1.0,
];

/// Extended precision position steps of tables 44–46.
pub const EXT_PRECISION: [i8; 4] = [1, 2, -1, -2];

/// Bed channel labels (the `RC_` labels of tables 12 and 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(clippy::upper_case_acronyms)]
pub enum BedChannel {
    L,
    R,
    C,
    LFE,
    Ls,
    Rs,
    Lb,
    Rb,
    Tfl,
    Tfr,
    Tsl,
    Tsr,
    Tbl,
    Tbr,
    Lw,
    Rw,
    LFE2,
}

impl BedChannel {
    /// Every label in the order of table 13 (the non-standard assignment order).
    pub const ALL: [Self; 17] = [
        Self::L,
        Self::R,
        Self::C,
        Self::LFE,
        Self::Ls,
        Self::Rs,
        Self::Lb,
        Self::Rb,
        Self::Tfl,
        Self::Tfr,
        Self::Tsl,
        Self::Tsr,
        Self::Tbl,
        Self::Tbr,
        Self::Lw,
        Self::Rw,
        Self::LFE2,
    ];

    /// Channels selected by a standard `bed_channel_assignment[]` value (table 12).
    #[must_use]
    pub fn from_standard(bits: u16) -> Vec<Self> {
        const GROUPS: [&[BedChannel]; 10] = [
            &[BedChannel::L, BedChannel::R],
            &[BedChannel::C],
            &[BedChannel::LFE],
            &[BedChannel::Ls, BedChannel::Rs],
            &[BedChannel::Lb, BedChannel::Rb],
            &[BedChannel::Tfl, BedChannel::Tfr],
            &[BedChannel::Tsl, BedChannel::Tsr],
            &[BedChannel::Tbl, BedChannel::Tbr],
            &[BedChannel::Lw, BedChannel::Rw],
            &[BedChannel::LFE2],
        ];
        let mut out = Vec::new();
        for (bit, group) in GROUPS.iter().enumerate() {
            if (bits >> bit) & 1 == 1 {
                out.extend_from_slice(group);
            }
        }
        out
    }

    /// Channels selected by a `nonstd_bed_channel_assignment[]` value (table 13).
    #[must_use]
    pub fn from_non_standard(bits: u32) -> Vec<Self> {
        Self::ALL
            .iter()
            .enumerate()
            .filter(|(bit, _)| (bits >> bit) & 1 == 1)
            .map(|(_, &label)| label)
            .collect()
    }
}

/// One bed instance of the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bed {
    /// `b_lfe_only`.
    pub lfe_only: bool,
    /// `b_standard_chan_assign` (meaningless for LFE-only beds).
    pub standard: bool,
    /// The channels, in bitstream (object) order.
    pub channels: Vec<BedChannel>,
}

/// `program_assignment()`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgramAssignment {
    /// `b_dyn_object_only_program`.
    pub dyn_object_only: bool,
    /// `content_description[]` as transmitted (bit 3 = element 0 = reserved,
    /// bit 2 = dynamic objects, bit 1 = ISF, bit 0 = beds).
    pub content_description: u8,
    /// `b_bed_chan_distribute`.
    pub bed_chan_distribute: bool,
    /// Bed instances (a dynamic-object-only program with an LFE has one LFE-only bed).
    pub beds: Vec<Bed>,
    /// `intermediate_spatial_format_idx` when ISF objects are present.
    pub isf_index: Option<u8>,
    /// Dynamic objects.
    pub dynamic_objects: usize,
    /// `reserved_data` bytes (with their padding).
    pub reserved_data: Vec<u8>,
}

impl ProgramAssignment {
    /// Objects that belong to beds.
    #[must_use]
    pub fn bed_objects(&self) -> usize {
        self.beds.iter().map(|b| b.channels.len()).sum()
    }

    /// Objects that belong to the intermediate spatial format.
    #[must_use]
    pub fn isf_objects(&self) -> usize {
        self.isf_index
            .and_then(|i| ISF_OBJECTS[usize::from(i & 7)])
            .unwrap_or(0)
    }

    /// Objects that are beds or ISF (the ones without render info).
    #[must_use]
    pub fn bed_or_isf_objects(&self) -> usize {
        self.bed_objects() + self.isf_objects()
    }

    /// All objects the program describes.
    #[must_use]
    pub fn objects(&self) -> usize {
        self.bed_or_isf_objects() + self.dynamic_objects
    }

    fn parse(reader: &mut BitReader<'_>, object_count: usize) -> Result<Self> {
        let mut p = Self {
            dyn_object_only: reader.read_bool()?,
            ..Self::default()
        };
        if p.dyn_object_only {
            let lfe = reader.read_bool()?;
            if lfe {
                p.beds.push(Bed {
                    lfe_only: true,
                    standard: true,
                    channels: vec![BedChannel::LFE],
                });
            }
            if object_count < p.bed_objects() {
                return malformed("dynamic-object-only program with an LFE but no objects");
            }
            p.dynamic_objects = object_count - p.bed_objects();
            return Ok(p);
        }
        p.content_description = reader.read(4)? as u8;
        if p.content_description & 1 != 0 {
            p.bed_chan_distribute = reader.read_bool()?;
            let instances = if reader.read_bool()? {
                usize::from(reader.read(3)? as u8) + 2
            } else {
                1
            };
            for _ in 0..instances {
                let lfe_only = reader.read_bool()?;
                let bed = if lfe_only {
                    Bed {
                        lfe_only,
                        standard: true,
                        channels: vec![BedChannel::LFE],
                    }
                } else if reader.read_bool()? {
                    Bed {
                        lfe_only,
                        standard: true,
                        channels: BedChannel::from_standard(reader.read(10)? as u16),
                    }
                } else {
                    Bed {
                        lfe_only,
                        standard: false,
                        channels: BedChannel::from_non_standard(reader.read(17)?),
                    }
                };
                p.beds.push(bed);
            }
        }
        if p.content_description & 2 != 0 {
            let idx = reader.read(3)? as u8;
            if ISF_OBJECTS[usize::from(idx)].is_none() {
                return malformed(format!("reserved intermediate_spatial_format_idx {idx}"));
            }
            p.isf_index = Some(idx);
        }
        if p.content_description & 4 != 0 {
            let mut n = reader.read(5)?;
            if n == 0x1F {
                n += reader.read(7)?;
            }
            p.dynamic_objects = n as usize + 1;
        }
        if p.content_description & 8 != 0 {
            let size = reader.read(4)? as usize + 1;
            p.reserved_data = read_bytes(reader, size)?;
        }
        Ok(p)
    }
}

/// Reads `n` bytes from an arbitrary bit position.
fn read_bytes(reader: &mut BitReader<'_>, n: usize) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(reader.read(8)? as u8);
    }
    Ok(v)
}

/// Timing of one property update (`block_update_info()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockTiming {
    /// `block_offset_factor`.
    pub block_offset_factor: u8,
    /// `ramp_duration` in samples.
    pub ramp_duration: u16,
}

/// `md_update_info()`: the timing shared by every object of an object element.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateTiming {
    /// `sample_offset` in samples.
    pub sample_offset: u16,
    /// One entry per update block.
    pub blocks: Vec<BlockTiming>,
}

impl UpdateTiming {
    fn parse(reader: &mut BitReader<'_>) -> Result<Self> {
        let sample_offset = match reader.read(2)? {
            0 => 0,
            1 => SAMPLE_OFFSET[reader.read(2)? as usize],
            2 => reader.read(5)? as u16,
            _ => return malformed("reserved sample_offset_code"),
        };
        let blocks = reader.read(3)? as usize + 1;
        let mut t = Self {
            sample_offset,
            blocks: Vec::with_capacity(blocks),
        };
        for _ in 0..blocks {
            let block_offset_factor = reader.read(6)? as u8;
            let ramp_duration = match reader.read(2)? {
                0 => 0,
                1 => 512,
                2 => 1536,
                _ => {
                    if reader.read_bool()? {
                        RAMP_DURATION[reader.read(4)? as usize]
                    } else {
                        reader.read(11)? as u16
                    }
                }
            };
            t.blocks.push(BlockTiming {
                block_offset_factor,
                ramp_duration,
            });
        }
        Ok(t)
    }
}

/// How the values of an info block were determined (tables 28 and 29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Defaults (the object is not active, or a bed/ISF object without render info).
    Default,
    /// Every value was signalled.
    Full,
    /// Every value was reused from the previous update block.
    Reuse,
    /// Some values were signalled, the rest reused.
    Mixed,
}

impl Status {
    fn from_code(code: u32) -> Self {
        match code & 3 {
            0 => Self::Default,
            1 => Self::Full,
            2 => Self::Reuse,
            _ => Self::Mixed,
        }
    }
}

/// How many object updates carry a gain that is not unity, and a size that is
/// not zero.
///
/// Both fields are parsed and neither has ever been seen in a real stream.
/// Dolby's Digital Plus and TrueHD encoders drop them, so nothing authored
/// through either can carry one, and the parse is held by hand-built payloads
/// alone. Counting them over whole streams is the only way to turn "never seen"
/// into a number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GainSizeCounts {
    /// Gains other than 0 dB, by decibel value.
    pub gains_db: BTreeMap<i8, u64>,
    /// Updates whose gain is a mute, counted apart: table 28's default for an
    /// object that is not active *is* a mute, so a mute is not evidence that
    /// anything authored one. Updates whose basic status is `Default` are not
    /// counted here at all, for the same reason.
    pub muted: u64,
    /// Updates carrying a non-zero `object_size`.
    pub sized: u64,
}

impl GainSizeCounts {
    /// Adds `other` into this.
    pub fn add(&mut self, other: &Self) {
        for (db, n) in &other.gains_db {
            *self.gains_db.entry(*db).or_default() += n;
        }
        self.muted += other.muted;
        self.sized += other.sized;
    }

    /// Whether anything at all was carried.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.gains_db.is_empty() && self.muted == 0 && self.sized == 0
    }
}

/// Object gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gain {
    /// Gain in dB (−49..=15).
    Db(i8),
    /// Muted (−∞ dB).
    MinusInfinity,
}

impl Gain {
    /// The gain as a linear factor.
    #[must_use]
    pub fn linear(self) -> f32 {
        match self {
            Self::Db(db) => 10f32.powf(f32::from(db) / 20.0),
            Self::MinusInfinity => 0.0,
        }
    }
}

/// `object_basic_info()` resolved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasicInfo {
    /// `object_gain`.
    pub gain: Gain,
    /// `object_priority` in 0..=1.
    pub priority: f32,
}

impl BasicInfo {
    /// Defaults of table 28 (status 0).
    pub const DEFAULT: Self = Self {
        gain: Gain::MinusInfinity,
        priority: 0.0,
    };

    /// Reads the block, starting from `prev` for values that are reused.
    fn parse(
        reader: &mut BitReader<'_>,
        status: Status,
        prev: Self,
        prev_object_gain: Gain,
    ) -> Result<Self> {
        let flags = if status == Status::Full {
            3
        } else {
            reader.read(2)?
        };
        let mut b = prev;
        // Table 30: obj_basic_info[1] is object_gain_idx and [0] is
        // b_default_object_priority; element 1 of two is bit 0.
        if flags & 1 != 0 {
            b.gain = match reader.read(2)? {
                0 => Gain::Db(0),
                1 => Gain::MinusInfinity,
                2 => {
                    let bits = reader.read(6)? as i8;
                    Gain::Db(if bits <= 14 { 15 - bits } else { 14 - bits })
                }
                _ => prev_object_gain,
            };
        }
        if flags & 2 != 0 {
            b.priority = if reader.read_bool()? {
                1.0
            } else {
                reader.read(5)? as f32 / 32.0
            };
        }
        Ok(b)
    }
}

/// Object distance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Distance {
    /// `b_object_distance_specified` was false.
    Unspecified,
    /// `b_object_at_infinity`.
    Infinity,
    /// `distance_factor` of table 15.
    Factor(f32),
}

/// Screen-relative positioning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRef {
    /// `screen_factor` in 1/8..=1.
    pub screen_factor: f32,
    /// `depth_factor` of table 16.
    pub depth_factor: f32,
}

/// `object_render_info()` resolved to standard-precision codes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderInfo {
    /// Position codes: x and y in 0..=63, z in −15..=15. 62 is the far wall;
    /// [`RenderInfo::position`] limits 63 to it.
    pub position_code: [i8; 3],
    /// The position of this block was coded differentially.
    pub differential: bool,
    /// Distance.
    pub distance: Distance,
    /// `zone_constraints_idx` (table 20).
    pub zone_constraints: u8,
    /// `b_enable_elevation`.
    pub enable_elevation: bool,
    /// Width, depth and height in 0..=1.
    pub size: [f32; 3],
    /// `object_size_idx` was 3, which table 17 reserves: no size was coded
    /// (clause 5.5.11 reads no bits for it) and `size` holds table 29's
    /// default, 0 on every axis. A reused block carries the flag on.
    pub size_reserved: bool,
    /// Screen reference when `b_object_use_screen_ref`.
    pub screen_ref: Option<ScreenRef>,
    /// `b_object_snap`.
    pub snap: bool,
}

impl RenderInfo {
    /// Defaults of table 29 (status 0).
    pub const DEFAULT: Self = Self {
        position_code: [31, 31, 0],
        differential: false,
        distance: Distance::Unspecified,
        zone_constraints: 0,
        enable_elevation: true,
        size: [0.0; 3],
        size_reserved: false,
        screen_ref: None,
        snap: false,
    };

    /// The position in room coordinates (x, y in 0..=1, z in −1..=1) with the
    /// extended precision steps of the extended object element (zeros when absent).
    #[must_use]
    pub fn position(&self, ext: [i8; 3]) -> [f32; 3] {
        let x = f32::from(self.position_code[0]) / 62.0 + f32::from(ext[0]) / 310.0;
        let y = f32::from(self.position_code[1]) / 62.0 + f32::from(ext[1]) / 310.0;
        let z = f32::from(self.position_code[2]) / 15.0 + f32::from(ext[2]) / 75.0;
        [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), z.clamp(-1.0, 1.0)]
    }

    fn parse(reader: &mut BitReader<'_>, status: Status, prev: Self, block: usize) -> Result<Self> {
        // The indices in clause 5.5.11 are bit numbers in this field.
        let flags = if status == Status::Full {
            15
        } else {
            reader.read(4)?
        };
        let mut r = prev;
        if flags & 1 != 0 {
            r.differential = if block == 0 {
                false
            } else {
                reader.read_bool()?
            };
            if r.differential {
                let dx = reader.read_signed(3)? as i8;
                let dy = reader.read_signed(3)? as i8;
                let dz = reader.read_signed(3)? as i8;
                r.position_code = [
                    (prev.position_code[0] + dx).clamp(0, 62),
                    (prev.position_code[1] + dy).clamp(0, 62),
                    (prev.position_code[2] + dz).clamp(-15, 15),
                ];
            } else {
                // 63 is past the wall. Clauses 5.6.1.1.8 and 5.6.1.1.9 limit
                // the position with its extended step, not the code.
                let x = reader.read(6)? as i8;
                let y = reader.read(6)? as i8;
                let sign: i8 = if reader.read_bool()? { 1 } else { -1 };
                let z = reader.read(4)? as i8;
                r.position_code = [x, y, sign * z];
            }
            r.distance = if reader.read_bool()? {
                if reader.read_bool()? {
                    Distance::Infinity
                } else {
                    Distance::Factor(DISTANCE_FACTOR[reader.read(4)? as usize])
                }
            } else {
                Distance::Unspecified
            };
        }
        if flags & 2 != 0 {
            r.zone_constraints = reader.read(3)? as u8;
            r.enable_elevation = reader.read_bool()?;
        }
        if flags & 4 != 0 {
            let size_idx = reader.read(2)?;
            r.size_reserved = size_idx == 3;
            r.size = match size_idx {
                0 => [0.0; 3],
                1 => {
                    let s = reader.read(5)? as f32 / 31.0;
                    [s, s, s]
                }
                2 => [
                    reader.read(5)? as f32 / 31.0,
                    reader.read(5)? as f32 / 31.0,
                    reader.read(5)? as f32 / 31.0,
                ],
                // Table 17 reserves 3 and the syntax reads nothing for it:
                // the rest of the payload is where it should be, and only the
                // size is unknown. It reads as table 29's default and is flagged.
                _ => [0.0; 3],
            };
        }
        if flags & 8 != 0 {
            r.screen_ref = if reader.read_bool()? {
                Some(ScreenRef {
                    screen_factor: (reader.read(3)? as f32 + 1.0) / 8.0,
                    depth_factor: DEPTH_FACTOR[reader.read(2)? as usize],
                })
            } else {
                None
            };
        }
        r.snap = reader.read_bool()?;
        Ok(r)
    }
}

/// One property update of one object (`object_info_block()`).
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectInfoBlock {
    /// `b_object_not_active`.
    pub not_active: bool,
    /// The object is a bed channel or an ISF object (no render info is coded).
    pub in_bed_or_isf: bool,
    /// How the basic info was determined.
    pub basic_status: Status,
    /// Gain and priority.
    pub basic: BasicInfo,
    /// How the render info was determined.
    pub render_status: Status,
    /// Position, size, zones, snap.
    pub render: RenderInfo,
    /// `additional_table_data` bytes (with their padding).
    pub additional_table_data: Vec<u8>,
}

/// `object_element()`: the property updates of every object.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectElement {
    /// Timing shared by all objects.
    pub timing: UpdateTiming,
    /// `reserved` bits when present.
    pub reserved: Option<u8>,
    /// `objects[object][block]`.
    pub objects: Vec<Vec<ObjectInfoBlock>>,
}

impl ObjectElement {
    fn parse(reader: &mut BitReader<'_>, object_count: usize, bed_or_isf: usize) -> Result<Self> {
        let timing = UpdateTiming::parse(reader)?;
        let reserved = if reader.read_bool()? {
            None
        } else {
            Some(reader.read(5)? as u8)
        };
        let blocks = timing.blocks.len();
        let mut objects = Vec::with_capacity(object_count);
        // gain of the previous object at each block index (0 dB before the first object)
        let mut prev_object_gain = vec![Gain::Db(0); blocks];
        for obj in 0..object_count {
            let in_bed_or_isf = obj < bed_or_isf;
            let mut updates: Vec<ObjectInfoBlock> = Vec::with_capacity(blocks);
            for blk in 0..blocks {
                let not_active = reader.read_bool()?;
                let basic_status = if not_active {
                    Status::Default
                } else if blk == 0 {
                    Status::Full
                } else {
                    Status::from_code(reader.read(2)?)
                };
                let prev_basic = if blk == 0 {
                    BasicInfo::DEFAULT
                } else {
                    updates[blk - 1].basic
                };
                let basic = match basic_status {
                    Status::Default => BasicInfo::DEFAULT,
                    Status::Full | Status::Mixed => {
                        BasicInfo::parse(reader, basic_status, prev_basic, prev_object_gain[blk])?
                    }
                    Status::Reuse => prev_basic,
                };
                let render_status = if not_active || in_bed_or_isf {
                    Status::Default
                } else if blk == 0 {
                    Status::Full
                } else {
                    Status::from_code(reader.read(2)?)
                };
                let prev_render = if blk == 0 {
                    RenderInfo::DEFAULT
                } else {
                    updates[blk - 1].render
                };
                let render = match render_status {
                    Status::Default => RenderInfo::DEFAULT,
                    Status::Full | Status::Mixed => {
                        RenderInfo::parse(reader, render_status, prev_render, blk)?
                    }
                    Status::Reuse => prev_render,
                };
                let additional_table_data = if reader.read_bool()? {
                    let size = reader.read(4)? as usize + 1;
                    read_bytes(reader, size)?
                } else {
                    Vec::new()
                };
                prev_object_gain[blk] = basic.gain;
                updates.push(ObjectInfoBlock {
                    not_active,
                    in_bed_or_isf,
                    basic_status,
                    basic,
                    render_status,
                    render,
                    additional_table_data,
                });
            }
            objects.push(updates);
        }
        Ok(Self {
            timing,
            reserved,
            objects,
        })
    }
}

/// Front/back balance of a trim configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Balance {
    /// −1 towards the front, +1 towards the back.
    pub sign: i8,
    /// Amount in 1/16..=1.
    pub amount: f32,
}

/// One trim configuration of a trim element.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrimConfig {
    /// `b_default_trim`.
    pub default_trim: bool,
    /// `b_disable_trim`.
    pub disable_trim: bool,
    /// `trim_centre` in dB.
    pub centre_db: Option<f32>,
    /// `trim_surround` in dB.
    pub surround_db: Option<f32>,
    /// `trim_height` in dB.
    pub height_db: Option<f32>,
    /// Balance in the top and bottom planes.
    pub balance_top_bottom: Option<Balance>,
    /// Balance in the listener plane.
    pub balance_listener: Option<Balance>,
    /// The `trim_surround` code when it is one of the codes 0 to 3 that
    /// table 36 reserves. Such a code gives no value: `surround_db` stays
    /// `None` and the code is kept here.
    pub surround_reserved: Option<u8>,
    /// The `trim_height` code when it is one of the codes 0 to 3 that
    /// table 37 reserves, as [`Self::surround_reserved`] is for surround.
    pub height_reserved: Option<u8>,
}

/// `trim_element()`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrimElement {
    /// `warp_mode`.
    pub warp_mode: u8,
    /// The two `reserved` bits after `warp_mode` (clause 5.5.12).
    pub reserved: u8,
    /// `global_trim_mode`.
    pub global_trim_mode: u8,
    /// Per-configuration trims when `global_trim_mode == 2`.
    pub configs: Vec<TrimConfig>,
    /// `b_disable_trim` per object when `b_disable_trim_per_obj`.
    pub disable_per_object: Option<Vec<bool>>,
}

impl TrimElement {
    fn parse(reader: &mut BitReader<'_>, object_count: usize) -> Result<Self> {
        let warp_mode = reader.read(2)? as u8;
        let reserved = reader.read(2)? as u8;
        let global_trim_mode = reader.read(2)? as u8;
        let mut configs = Vec::new();
        if global_trim_mode == 2 {
            for _ in 0..TRIM_CONFIGS {
                let mut c = TrimConfig {
                    default_trim: reader.read_bool()?,
                    ..TrimConfig::default()
                };
                if !c.default_trim {
                    c.disable_trim = reader.read_bool()?;
                    if !c.disable_trim {
                        let presence = reader.read(5)?;
                        if presence & 1 != 0 {
                            c.centre_db = Some(TRIM_DB[reader.read(4)? as usize]);
                        }
                        // Tables 36 and 37 reserve codes 0 to 3 of surround
                        // and height (table 35's +6 to +0.75 dB are centre
                        // values): such a code gives no value and is kept.
                        if presence & 2 != 0 {
                            let code = reader.read(4)? as u8;
                            if code < 4 {
                                c.surround_reserved = Some(code);
                            } else {
                                c.surround_db = Some(TRIM_DB[usize::from(code)]);
                            }
                        }
                        if presence & 4 != 0 {
                            let code = reader.read(4)? as u8;
                            if code < 4 {
                                c.height_reserved = Some(code);
                            } else {
                                c.height_db = Some(TRIM_DB[usize::from(code)]);
                            }
                        }
                        if presence & 8 != 0 {
                            c.balance_top_bottom = Some(read_balance(reader)?);
                        }
                        if presence & 16 != 0 {
                            c.balance_listener = Some(read_balance(reader)?);
                        }
                    }
                }
                configs.push(c);
            }
        }
        let disable_per_object = if reader.read_bool()? {
            let mut v = Vec::with_capacity(object_count);
            for _ in 0..object_count {
                v.push(reader.read_bool()?);
            }
            Some(v)
        } else {
            None
        };
        Ok(Self {
            warp_mode,
            reserved,
            global_trim_mode,
            configs,
            disable_per_object,
        })
    }
}

fn read_balance(reader: &mut BitReader<'_>) -> Result<Balance> {
    let sign = if reader.read_bool()? { 1 } else { -1 };
    let amount = (reader.read(4)? as f32 + 1.0) / 16.0;
    Ok(Balance { sign, amount })
}

/// `extended_object_element()`: divergence and extended precision positions,
/// `[object][block]`, for dynamic objects only (beds, ISF and inactive objects
/// read as 0).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExtendedObjectElement {
    /// `object_divergence` per object and block when `b_obj_div_block`.
    pub divergence: Option<Vec<Vec<f32>>>,
    /// Extended precision steps (x, y, z) per object and block when `b_ext_prec_pos_block`.
    pub ext_precision: Option<Vec<Vec<[i8; 3]>>>,
    /// Blocks whose divergence was coded with the reserved `object_div_mode`
    /// 3, in bitstream order; their `divergence` reads as 0.
    pub reserved_divergence: Vec<ReservedDivergence>,
    /// Blocks whose divergence was coded with `object_div_mode` 2 and the
    /// `object_div_code` 0 that table 42 reserves, in bitstream order;
    /// their `divergence` reads as 0, and `code` is 0.
    pub reserved_divergence_codes: Vec<ReservedDivergence>,
}

/// One block whose divergence was coded with the reserved `object_div_mode` 3
/// (ETSI TS 103 420 V1.2.1, table 40). Its six `object_div_code` bits are read
/// (clause 5.5.14) and kept here; the divergence of the block reads as 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReservedDivergence {
    /// Object index (bitstream order, beds first).
    pub object: usize,
    /// Update block index.
    pub block: usize,
    /// The `object_div_code` bits that came with it, uninterpreted.
    pub code: u8,
}

impl ExtendedObjectElement {
    fn parse(
        reader: &mut BitReader<'_>,
        objects: &ObjectElement,
        bed_or_isf: usize,
    ) -> Result<Self> {
        let mut e = Self::default();
        let blocks = objects.timing.blocks.len();
        if reader.read_bool()? {
            let mut all = Vec::with_capacity(objects.objects.len());
            for (obj, updates) in objects.objects.iter().enumerate() {
                let mut per_block = Vec::with_capacity(blocks);
                let mut previous = 0.0f32;
                for (block, update) in updates.iter().take(blocks).enumerate() {
                    let value = if update.not_active || obj < bed_or_isf {
                        0.0
                    } else if reader.read_bool()? {
                        match reader.read(2)? {
                            // Table 42 reserves code 0 of mode 2 (code 1 is a
                            // divergence of 0): it reads as 0, as table 42's
                            // first entry, and the block is kept.
                            2 if reader.peek(6)? == 0 => {
                                reader.skip(6)?;
                                e.reserved_divergence_codes.push(ReservedDivergence {
                                    object: obj,
                                    block,
                                    code: 0,
                                });
                                0.0
                            }
                            0 => DIVERGENCE_TABLE[reader.read(2)? as usize],
                            1 => previous,
                            2 => DIVERGENCE_CODE[reader.read(6)? as usize],
                            // Table 40 reserves mode 3, and clause 5.5.14 reads
                            // the six bits of a code for it as for mode 2. No
                            // table gives it a value: it reads as 0, as a
                            // divergence that is not coded does, and is kept.
                            _ => {
                                let code = reader.read(6)? as u8;
                                e.reserved_divergence.push(ReservedDivergence {
                                    object: obj,
                                    block,
                                    code,
                                });
                                0.0
                            }
                        }
                    } else {
                        0.0
                    };
                    previous = value;
                    per_block.push(value);
                }
                all.push(per_block);
            }
            e.divergence = Some(all);
        }
        if reader.read_bool()? {
            let mut all = Vec::with_capacity(objects.objects.len());
            for (obj, updates) in objects.objects.iter().enumerate() {
                let mut per_block = Vec::with_capacity(blocks);
                for update in updates.iter().take(blocks) {
                    let mut steps = [0i8; 3];
                    if !update.not_active && obj >= bed_or_isf && reader.read_bool()? {
                        // The syntax asks element 2 for x, and element 2 of
                        // three is bit 0; see docs/oamd.md for the measure.
                        let presence = reader.read(3)?;
                        if presence & 1 != 0 {
                            steps[0] = EXT_PRECISION[reader.read(2)? as usize];
                        }
                        if presence & 2 != 0 {
                            steps[1] = EXT_PRECISION[reader.read(2)? as usize];
                        }
                        if presence & 4 != 0 {
                            steps[2] = EXT_PRECISION[reader.read(2)? as usize];
                        }
                    }
                    per_block.push(steps);
                }
                all.push(per_block);
            }
            e.ext_precision = Some(all);
        }
        Ok(e)
    }
}

/// The body of an `oa_element`.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// `object_element()`.
    Object(ObjectElement),
    /// `trim_element()`.
    Trim(TrimElement),
    /// `extended_object_element()`.
    ExtendedObject(ExtendedObjectElement),
    /// An element of unknown or reserved id, kept as its bytes.
    Unknown(Vec<u8>),
}

/// `oa_element_md()`: an element with its framing.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementMd {
    /// `oa_element_id_idx`.
    pub id: u8,
    /// `oa_element_size` in bytes.
    pub size_bytes: usize,
    /// `alternate_object_data_id_idx` when present.
    pub alternate_id: Option<u8>,
    /// `b_discard_unknown_element`.
    pub discard_unknown: bool,
    /// The element.
    pub element: Element,
    /// The element fitted inside its declared size (a stream at hand declares a
    /// too-small size for its very first payload; the element is parsed anyway).
    pub size_ok: bool,
    /// Padding bits between the element and its declared end.
    pub padding_bits: usize,
    /// Whether the padding bits were all zero.
    pub padding_zero: bool,
}

/// The body of one element, ending at bit `end` when its id is unknown.
fn read_element(
    r: &mut BitReader<'_>,
    id: u8,
    end: usize,
    object_count: usize,
    bed_or_isf: usize,
    objects: Option<&ObjectElement>,
) -> Result<Element> {
    Ok(match id {
        ELEMENT_OBJECT => Element::Object(ObjectElement::parse(r, object_count, bed_or_isf)?),
        ELEMENT_TRIM => Element::Trim(TrimElement::parse(r, object_count)?),
        // Its syntax counts the blocks and asks the activity of the objects of
        // an object element, and it is read against the one it was written
        // for: the first object element, with none between them. One with no
        // object element before it, or after a second one (an alternate set,
        // which the standard does not describe without alternate ids), has
        // nothing it can be read against and is kept as its bytes.
        ELEMENT_EXTENDED_OBJECT => match objects {
            Some(objects) => {
                Element::ExtendedObject(ExtendedObjectElement::parse(r, objects, bed_or_isf)?)
            }
            None => Element::Unknown(read_raw(r, end)?),
        },
        _ => Element::Unknown(read_raw(r, end)?),
    })
}

/// The bits up to `end`, as bytes, the last one filled from the top.
fn read_raw(r: &mut BitReader<'_>, end: usize) -> Result<Vec<u8>> {
    let bits = end - r.position();
    let mut raw = Vec::with_capacity(bits.div_ceil(8));
    let mut left = bits;
    while left >= 8 {
        raw.push(r.read(8)? as u8);
        left -= 8;
    }
    if left > 0 {
        raw.push((r.read(left as u32)? << (8 - left)) as u8);
    }
    Ok(raw)
}

/// A parsed `object_audio_metadata_payload()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Oamd {
    /// `oa_md_version_bits` (with its extension).
    pub version: u8,
    /// `object_count`.
    pub object_count: usize,
    /// `program_assignment()`.
    pub program: ProgramAssignment,
    /// `b_alternate_object_data_present`.
    pub alternate_object_data_present: bool,
    /// The elements in order.
    pub elements: Vec<ElementMd>,
    /// Padding bits after the last element.
    pub padding_bits: usize,
    /// Whether the trailing padding was all zero.
    pub padding_zero: bool,
}

impl Oamd {
    /// The programme a payload is of, without a look at its elements. That
    /// those read is for [`Oamd::parse`] to say.
    pub fn parse_program(bytes: &[u8]) -> Result<ProgramAssignment> {
        Ok(Self::head(&mut BitReader::new(bytes))?.2)
    }

    /// `oa_md_version_bits`, `object_count` and `program_assignment()`.
    fn head(r: &mut BitReader<'_>) -> Result<(u8, usize, ProgramAssignment)> {
        let mut version = r.read(2)? as u8;
        if version == 3 {
            version += r.read(3)? as u8;
        }
        let mut count = r.read(5)?;
        if count == 0x1F {
            count += r.read(7)?;
        }
        let object_count = count as usize + 1;
        let program = ProgramAssignment::parse(r, object_count)?;
        if program.objects() != object_count {
            return malformed(format!(
                "program assignment describes {} objects but object_count is {object_count}",
                program.objects()
            ));
        }
        Ok((version, object_count, program))
    }

    /// Parses a payload.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = BitReader::new(bytes);
        let r = &mut reader;
        let (version, object_count, program) = Self::head(r)?;
        let alternate_object_data_present = r.read_bool()?;
        let mut elements_count = r.read(4)?;
        if elements_count == 0xF {
            elements_count += r.read(5)?;
        }
        let mut elements: Vec<ElementMd> = Vec::with_capacity(elements_count as usize);
        // The first object element, and whether another has come since: an
        // extended object element is read only against the first, with no
        // other between them (see `read_element`).
        let mut object_element: Option<usize> = None;
        let mut another_object_element = false;
        for index in 0..elements_count {
            let id = r.read(4)? as u8;
            let size_bytes = r.read_variable_bits_max(4, 4)? as usize + 1;
            let declared_end = r.position() + size_bytes * 8;
            let fits = declared_end <= r.len_bits();
            // The last element may overrun: encoders write the first payload of
            // a segment with another payload's size, and the element is all there
            // with less than a byte of fill left. One with another after it may
            // not, because the next one starts where it ends.
            if !fits && index + 1 != elements_count {
                return malformed(format!(
                    "element {id} of {size_bytes} bytes runs past the payload"
                ));
            }
            let end = declared_end.min(r.len_bits());
            let alternate_id = if alternate_object_data_present {
                Some(r.read(4)? as u8)
            } else {
                None
            };
            let discard_unknown = r.read_bool()?;
            let bed_or_isf = program.bed_or_isf_objects();
            let objects =
                object_element
                    .filter(|_| !another_object_element)
                    .and_then(|i: usize| match &elements[i].element {
                        Element::Object(o) => Some(o),
                        _ => None,
                    });
            let past_the_payload =
                || format!("element {id} of {size_bytes} bytes runs past the payload");
            let element = match read_element(r, id, end, object_count, bed_or_isf, objects) {
                Ok(e) => e,
                // Out of bits past the payload: this one really is cut short.
                Err(OamdError::Bits(_)) if !fits => return malformed(past_the_payload()),
                Err(e) => return Err(e),
            };
            if id == ELEMENT_OBJECT {
                if object_element.is_none() {
                    object_element = Some(elements.len());
                } else {
                    another_object_element = true;
                }
            }
            let size_ok = fits && r.position() <= end;
            let padding_bits = end.saturating_sub(r.position());
            let padding_zero = padding_is_zero(r, padding_bits)?;
            // What shows that an element past the payload is all there and only its
            // size is wrong: its syntax ran out at the end of the payload, less than
            // a byte of zero fill before it. An unknown element has no syntax to ask.
            if !fits
                && (matches!(element, Element::Unknown(_)) || padding_bits >= 8 || !padding_zero)
            {
                return malformed(past_the_payload());
            }
            elements.push(ElementMd {
                id,
                size_bytes,
                alternate_id,
                discard_unknown,
                element,
                size_ok,
                padding_bits,
                padding_zero,
            });
        }
        let padding_bits = r.remaining();
        let padding_zero = padding_is_zero(r, padding_bits)?;
        Ok(Self {
            version,
            object_count,
            program,
            alternate_object_data_present,
            elements,
            padding_bits,
            padding_zero,
        })
    }

    /// Counts the object gains that are not unity and the sizes that are not
    /// zero. See [`GainSizeCounts`] for why the two are asked about together
    /// and why a mute is counted apart.
    #[must_use]
    pub fn gain_and_size_counts(&self) -> GainSizeCounts {
        let mut counts = GainSizeCounts::default();
        for e in &self.elements {
            let Element::Object(o) = &e.element else {
                continue;
            };
            for updates in &o.objects {
                for u in updates {
                    if u.basic_status != Status::Default {
                        match u.basic.gain {
                            Gain::Db(0) => {}
                            Gain::Db(db) => *counts.gains_db.entry(db).or_default() += 1,
                            Gain::MinusInfinity => counts.muted += 1,
                        }
                    }
                    if u.render_status != Status::Default && u.render.size != [0.0_f32; 3] {
                        counts.sized += 1;
                    }
                }
            }
        }
        counts
    }

    /// The object element, if any.
    #[must_use]
    pub fn object_element(&self) -> Option<&ObjectElement> {
        self.elements.iter().find_map(|e| match &e.element {
            Element::Object(o) => Some(o),
            _ => None,
        })
    }

    /// The extended object element, if any.
    #[must_use]
    pub fn extended_object_element(&self) -> Option<&ExtendedObjectElement> {
        self.elements.iter().find_map(|e| match &e.element {
            Element::ExtendedObject(x) => Some(x),
            _ => None,
        })
    }

    /// The trim element, if any.
    #[must_use]
    pub fn trim_element(&self) -> Option<&TrimElement> {
        self.elements.iter().find_map(|e| match &e.element {
            Element::Trim(t) => Some(t),
            _ => None,
        })
    }

    /// Whether the payload declares the syntax version this parser reads.
    /// Clause 5.6.0.1 says the version determines the syntax and V1.2.1
    /// defines version 0 alone; a payload of another version is read with
    /// that syntax all the same, and its size and object count checks are
    /// what would catch a syntax that differs.
    #[must_use]
    pub fn version_is_known(&self) -> bool {
        self.version == OAMD_SYNTAX_VERSION
    }

    /// The reserved codes this payload carries and was read on past:
    /// `object_size_idx` 3 (table 17), `object_div_mode` 3 (table 40),
    /// `trim_surround` and `trim_height` 0 to 3 (tables 36 and 37),
    /// `global_trim_mode` 3 (table 33), `object_div_code` 0 (table 42) and
    /// `zone_constraints_idx` 6 and 7 (table 20). Beside them the position
    /// codes past the wall, which have a value: the wall.
    #[must_use]
    pub fn reserved_values(&self) -> ReservedValues {
        let mut r = ReservedValues::default();
        for e in &self.elements {
            match &e.element {
                Element::Object(o) => {
                    let coded = || {
                        o.objects
                            .iter()
                            .flatten()
                            .filter(|u| u.render_status != Status::Default)
                    };
                    r.sizes += coded().filter(|u| u.render.size_reserved).count();
                    r.zones += coded().filter(|u| u.render.zone_constraints >= 6).count();
                    r.positions += coded()
                        .filter(|u| u.render.position_code[..2].contains(&63))
                        .count();
                }
                Element::ExtendedObject(x) => {
                    r.divergences += x.reserved_divergence.len();
                    r.divergence_codes += x.reserved_divergence_codes.len();
                }
                Element::Trim(t) => {
                    if t.global_trim_mode == 3 {
                        r.global_trim_modes += 1;
                    }
                    r.trim_codes += t
                        .configs
                        .iter()
                        .map(|c| {
                            usize::from(c.surround_reserved.is_some())
                                + usize::from(c.height_reserved.is_some())
                        })
                        .sum::<usize>();
                }
                Element::Unknown(_) => {}
            }
        }
        r
    }

    /// The elements of this payload that are kept without being read, or
    /// read and standing in for data the payload does not carry, and the
    /// padding that is not zero. See [`UnreadElements`].
    ///
    /// The element read for an id with a syntax is the first of that id
    /// (as [`Oamd::object_element`] and its siblings take it); an extended
    /// object element the parser kept as its bytes had no object element
    /// to be read against.
    #[must_use]
    pub fn unread_elements(&self) -> UnreadElements {
        let mut u = UnreadElements::default();
        let mut read: Vec<u8> = Vec::new();
        for (index, e) in self.elements.iter().enumerate() {
            let item = UnreadElement {
                index,
                id: e.id,
                size_bytes: e.size_bytes,
                alternate_id: e.alternate_id,
                discard_unknown: e.discard_unknown,
            };
            match &e.element {
                Element::Unknown(_) if e.id == ELEMENT_EXTENDED_OBJECT => {
                    u.unread_extended.push(item);
                }
                Element::Unknown(_) => u.unknown.push(item),
                _ if read.contains(&e.id) => u.repeated.push(item),
                _ => {
                    read.push(e.id);
                    if e.alternate_id.is_some_and(|k| k != 0) {
                        u.alternate_ids.push(item);
                    }
                }
            }
            if !e.padding_zero {
                u.nonzero_padding.push(item);
            }
            if let Element::Trim(t) = &e.element
                && t.reserved != 0
            {
                u.nonzero_trim_reserved += 1;
            }
        }
        u.nonzero_trailing_padding = !self.padding_zero;
        u
    }
}

/// What [`Oamd::reserved_values`] counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReservedValues {
    /// Updates whose size is the reserved `object_size_idx` 3, a reused one
    /// included.
    pub sizes: usize,
    /// Blocks of the reserved `object_div_mode` 3.
    pub divergences: usize,
    /// `trim_surround` and `trim_height` values of a code 0 to 3 (tables 36
    /// and 37), one per field of each trim configuration that carries one.
    pub trim_codes: usize,
    /// Trim elements whose `global_trim_mode` is the reserved 3 (table 33).
    pub global_trim_modes: usize,
    /// Blocks whose `object_div_code` is the reserved 0 (table 42), coded
    /// with `object_div_mode` 2.
    pub divergence_codes: usize,
    /// Updates whose `zone_constraints_idx` is the reserved 6 or 7
    /// (table 20), a reused one included.
    pub zones: usize,
    /// Updates whose `pos3D_X_bits` or `pos3D_Y_bits` is 63, a reused one
    /// included: 63 / 62 is past the wall, and clauses 5.6.1.1.8 and 5.6.1.1.9
    /// limit it to 1. The value is the standard's, and nothing is lost.
    pub positions: usize,
}

impl ReservedValues {
    /// Whether there were none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sizes == 0
            && self.divergences == 0
            && self.trim_codes == 0
            && self.global_trim_modes == 0
            && self.divergence_codes == 0
            && self.zones == 0
            && self.positions == 0
    }
}

/// One element of a payload that the parser keeps without reading it, or
/// reads and nobody uses: where it is and what its framing says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnreadElement {
    /// Its index among the payload's elements.
    pub index: usize,
    /// `oa_element_id_idx`.
    pub id: u8,
    /// `oa_element_size` in bytes.
    pub size_bytes: usize,
    /// `alternate_object_data_id_idx` when present.
    pub alternate_id: Option<u8>,
    /// `b_discard_unknown_element`.
    pub discard_unknown: bool,
}

/// What [`Oamd::unread_elements`] finds: the elements of a payload no
/// output reads, and the padding that is not zero.
///
/// Every element of a payload is either read (the first object element,
/// the first trim element, the extended object element read against the
/// first object element) or in exactly one of `unknown`,
/// `unread_extended` and `repeated`. `alternate_ids` names elements that
/// are read, and so overlaps none of the three.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnreadElements {
    /// Elements of an id table 26 reserves: 0, 3, 4 and 6 to 15.
    pub unknown: Vec<UnreadElement>,
    /// Extended object elements kept as their bytes because there is no
    /// object element to read them against: none before them, or a second
    /// one between (clause 5.5.13; see `read_element`).
    pub unread_extended: Vec<UnreadElement>,
    /// Elements of an id with a syntax after the first of that id: a
    /// second object, trim or extended object element, an alternate set.
    pub repeated: Vec<UnreadElement>,
    /// Elements that are read and carry an `alternate_object_data_id_idx`
    /// other than 0, which table 27 reserves.
    pub alternate_ids: Vec<UnreadElement>,
    /// Elements whose padding up to their declared size is not all zero.
    pub nonzero_padding: Vec<UnreadElement>,
    /// The padding after the last element is not all zero.
    pub nonzero_trailing_padding: bool,
    /// Trim elements whose two `reserved` bits (clause 5.5.12) are not 0.
    pub nonzero_trim_reserved: usize,
}

impl UnreadElements {
    /// Whether the payload has nothing of the kind.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// The `oa_md_version_bits` value whose syntax TS 103 420 V1.2.1 defines.
pub const OAMD_SYNTAX_VERSION: u8 = 0;

/// Consumes `bits` padding bits and reports whether they were all zero.
fn padding_is_zero(reader: &mut BitReader<'_>, bits: usize) -> Result<bool> {
    let mut zero = true;
    let mut left = bits;
    while left > 0 {
        let n = left.min(32);
        if reader.read(n as u32)? != 0 {
            zero = false;
        }
        left -= n;
    }
    Ok(zero)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Clone)]
    struct Bits {
        bytes: Vec<u8>,
        len: usize,
    }

    impl Bits {
        fn push(&mut self, n: usize, value: u64) {
            for i in (0..n).rev() {
                let bit = (value >> i) & 1;
                if self.len.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if bit == 1 {
                    let idx = self.len / 8;
                    self.bytes[idx] |= 0x80 >> (self.len % 8);
                }
                self.len += 1;
            }
        }

        fn append(&mut self, other: &Bits) {
            for i in 0..other.len {
                let bit = (other.bytes[i / 8] >> (7 - i % 8)) & 1;
                self.push(1, u64::from(bit));
            }
        }

        fn finish(mut self) -> Vec<u8> {
            while !self.len.is_multiple_of(8) {
                self.push(1, 0);
            }
            self.bytes
        }
    }

    /// Wraps element bodies into a payload: version 0, dynamic-object-only
    /// program with an LFE, `object_count` objects.
    fn payload(object_count: u64, alternate: bool, bodies: &[(u8, Bits)]) -> Vec<u8> {
        let mut w = Bits::default();
        w.push(2, 0); // version
        w.push(5, object_count - 1);
        w.push(1, 1); // dyn object only
        w.push(1, 1); // lfe present
        w.push(1, u64::from(alternate));
        w.push(4, bodies.len() as u64);
        for (id, body) in bodies {
            // alternate id + discard flag + body, padded to bytes
            let inner_bits = usize::from(alternate) * 4 + 1 + body.len;
            let size = inner_bits.div_ceil(8);
            w.push(4, u64::from(*id));
            w.push(4, size as u64 - 1);
            w.push(1, 0); // no more size groups
            if alternate {
                w.push(4, 0);
            }
            w.push(1, 0); // discard unknown
            w.append(body);
            for _ in body.len + usize::from(alternate) * 4 + 1..size * 8 {
                w.push(1, 0);
            }
        }
        w.finish()
    }

    fn object_element_body() -> Bits {
        object_element_body_with_zone(2)
    }

    /// [`object_element_body`] with the dynamic object's
    /// `zone_constraints_idx` set to `zone`.
    fn object_element_body_with_zone(zone: u64) -> Bits {
        let mut b = Bits::default();
        // md_update_info: sample_offset_code 1, idx 2 (18 samples), one block
        b.push(2, 1);
        b.push(2, 2);
        b.push(3, 0);
        b.push(6, 5); // block_offset_factor
        b.push(2, 1); // ramp 512
        b.push(1, 1); // reserved data not present
        // object 0: LFE bed, active, basic full: gain idx 2 bits 20 -> -6 dB, priority default
        b.push(1, 0);
        b.push(2, 2);
        b.push(6, 20);
        b.push(1, 1);
        b.push(1, 0); // no additional table data
        // object 1: dynamic, active; basic: gain idx 0, priority bits 16 (0.5)
        b.push(1, 0);
        b.push(2, 0);
        b.push(1, 0);
        b.push(5, 16);
        // render full: absolute position x 31, y 62, z +15; distance factor idx 3 (2.0)
        b.push(6, 31);
        b.push(6, 62);
        b.push(1, 1);
        b.push(4, 15);
        b.push(1, 1);
        b.push(1, 0);
        b.push(4, 3);
        b.push(3, zone); // zone_constraints_idx (2: side excluded)
        b.push(1, 0); // no elevation
        b.push(2, 1); // uniform size
        b.push(5, 31); // 1.0
        b.push(1, 1); // screen ref
        b.push(3, 7); // screen factor 1.0
        b.push(2, 3); // depth factor 2.0
        b.push(1, 1); // snap
        b.push(1, 0); // no additional table data
        // object 2: not active
        b.push(1, 1);
        b.push(1, 0);
        b
    }

    /// What a stream would have to carry for the two open rows to close.
    ///
    /// Object gain and object size are parsed and have never been seen in any
    /// real stream: both Dolby encoders drop them, so nothing authored through
    /// either can carry one and only a stream someone else made can answer it.
    /// Counting them is how "never seen" becomes a number, and a counter with
    /// no test is a number nobody should trust.
    ///
    /// The fixture has all three cases in it: a bed object at -6 dB, a dynamic
    /// object at unity with a full-scale size, and a third that is not active.
    /// The inactive one must **not** count as a mute, because table 28's
    /// default for an object that is not active is a mute -- counting it would
    /// make every ordinary stream look as though it carried authored gains.
    #[test]
    fn a_non_unity_gain_and_a_non_zero_size_are_counted_and_an_inactive_object_is_not() {
        let bytes = payload(3, false, &[(ELEMENT_OBJECT, object_element_body())]);
        let oamd = Oamd::parse(&bytes).unwrap();

        // the fixture says what is in it, so the counts are read off that
        let obj = oamd.object_element().unwrap();
        assert_eq!(obj.objects[0][0].basic.gain, Gain::Db(-6));
        assert_eq!(obj.objects[1][0].basic.gain, Gain::Db(0));
        assert_eq!(obj.objects[1][0].render.size, [1.0, 1.0, 1.0]);
        assert!(obj.objects[2][0].not_active);

        let counts = oamd.gain_and_size_counts();
        assert_eq!(counts.gains_db, BTreeMap::from([(-6_i8, 1_u64)]));
        assert_eq!(counts.sized, 1);
        assert_eq!(
            counts.muted, 0,
            "an object that is not active carries table 28's mute and must not \
             be counted as an authored one"
        );
        assert!(!counts.is_empty());

        // and adding is adding
        let mut total = GainSizeCounts::default();
        total.add(&counts);
        total.add(&counts);
        assert_eq!(total.gains_db, BTreeMap::from([(-6_i8, 2_u64)]));
        assert_eq!(total.sized, 2);
        assert!(GainSizeCounts::default().is_empty());
    }

    #[test]
    fn parses_a_single_block_object_element() {
        let bytes = payload(3, false, &[(ELEMENT_OBJECT, object_element_body())]);
        let oamd = Oamd::parse(&bytes).unwrap();
        assert_eq!(oamd.version, 0);
        assert_eq!(oamd.object_count, 3);
        assert!(oamd.program.dyn_object_only);
        assert_eq!(oamd.program.beds.len(), 1);
        assert_eq!(oamd.program.beds[0].channels, vec![BedChannel::LFE]);
        assert_eq!(oamd.program.dynamic_objects, 2);
        assert_eq!(oamd.elements.len(), 1);
        assert!(oamd.elements[0].padding_zero && oamd.padding_zero);
        assert!(oamd.elements[0].padding_bits < 8);
        let obj = oamd.object_element().unwrap();
        assert_eq!(obj.timing.sample_offset, 18);
        assert_eq!(obj.timing.blocks.len(), 1);
        assert_eq!(obj.timing.blocks[0].block_offset_factor, 5);
        assert_eq!(obj.timing.blocks[0].ramp_duration, 512);
        assert_eq!(obj.objects.len(), 3);
        let lfe = &obj.objects[0][0];
        assert!(lfe.in_bed_or_isf && !lfe.not_active);
        assert_eq!(lfe.basic.gain, Gain::Db(-6));
        assert_eq!(lfe.basic.priority, 1.0);
        assert_eq!(lfe.render_status, Status::Default);
        let dynamic = &obj.objects[1][0];
        assert_eq!(dynamic.basic.gain, Gain::Db(0));
        assert_eq!(dynamic.basic.priority, 0.5);
        assert_eq!(dynamic.render_status, Status::Full);
        assert_eq!(dynamic.render.position_code, [31, 62, 15]);
        assert_eq!(dynamic.render.position([0; 3]), [0.5, 1.0, 1.0]);
        assert_eq!(dynamic.render.distance, Distance::Factor(2.0));
        assert_eq!(dynamic.render.zone_constraints, 2);
        assert!(!dynamic.render.enable_elevation);
        assert_eq!(dynamic.render.size, [1.0; 3]);
        assert_eq!(
            dynamic.render.screen_ref,
            Some(ScreenRef {
                screen_factor: 1.0,
                depth_factor: 2.0
            })
        );
        assert!(dynamic.render.snap);
        let silent = &obj.objects[2][0];
        assert!(silent.not_active);
        assert_eq!(silent.basic, BasicInfo::DEFAULT);
        assert_eq!(silent.render, RenderInfo::DEFAULT);
    }

    #[test]
    fn reuse_mixed_and_differential_updates_follow_the_previous_block() {
        let mut b = Bits::default();
        b.push(2, 0); // sample offset 0
        b.push(3, 1); // two blocks
        b.push(6, 0);
        b.push(2, 0); // ramp 0
        b.push(6, 40);
        b.push(2, 3); // ramp coded
        b.push(1, 1); // by index
        b.push(4, 8); // 1024
        b.push(1, 0); // reserved present
        b.push(5, 0b10101);
        // object 0 (LFE bed): block 0 full basic: gain idx 3 -> previous object (0 dB), priority default
        b.push(1, 0);
        b.push(2, 3);
        b.push(1, 1);
        b.push(1, 0);
        // block 1: basic status reuse
        b.push(1, 0);
        b.push(2, 2);
        b.push(1, 0);
        // object 1 (dynamic): block 0 full: gain idx 3 -> gain of object 0 at block 0 (0 dB)
        b.push(1, 0);
        b.push(2, 3);
        b.push(1, 1);
        // render full: x 10, y 20, z -3, no distance, zone 0, elevation, size 0, no screen, no snap
        b.push(6, 10);
        b.push(6, 20);
        b.push(1, 0);
        b.push(4, 3);
        b.push(1, 0);
        b.push(3, 0);
        b.push(1, 1);
        b.push(2, 0);
        b.push(1, 0);
        b.push(1, 0);
        b.push(1, 0);
        // block 1: basic mixed (only gain: idx 2 bits 3 -> 12 dB); render mixed: position only,
        // differential (+3, -4, +2), distance infinity; snap 1
        b.push(1, 0);
        b.push(2, 3);
        // obj_basic_info[]: [0] (priority) 0, [1] (gain) 1, table 30; element 0 is sent first
        b.push(2, 0b01);
        b.push(2, 2);
        b.push(6, 3);
        b.push(2, 3);
        b.push(4, 0b0001); // obj_render_info[]: position at bit 0
        b.push(1, 1);
        b.push(3, 0b011);
        b.push(3, 0b100);
        b.push(3, 0b010);
        b.push(1, 1);
        b.push(1, 1);
        b.push(1, 1);
        b.push(1, 0);
        let bytes = payload(2, true, &[(ELEMENT_OBJECT, b)]);
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(oamd.alternate_object_data_present);
        assert_eq!(oamd.elements[0].alternate_id, Some(0));
        let obj = oamd.object_element().unwrap();
        assert_eq!(obj.reserved, Some(0b10101));
        assert_eq!(obj.timing.blocks[1].ramp_duration, 1024);
        assert_eq!(obj.objects[0][0].basic.gain, Gain::Db(0));
        assert_eq!(obj.objects[0][1].basic_status, Status::Reuse);
        assert_eq!(obj.objects[0][1].basic, obj.objects[0][0].basic);
        let d0 = &obj.objects[1][0];
        let d1 = &obj.objects[1][1];
        assert_eq!(d0.basic.gain, Gain::Db(0));
        assert_eq!(d0.render.position_code, [10, 20, -3]);
        assert_eq!(d1.basic_status, Status::Mixed);
        assert_eq!(d1.basic.gain, Gain::Db(12));
        assert_eq!(d1.basic.priority, 1.0, "priority reused");
        assert_eq!(d1.render_status, Status::Mixed);
        assert!(d1.render.differential);
        assert_eq!(d1.render.position_code, [13, 16, -1]);
        assert_eq!(d1.render.distance, Distance::Infinity);
        assert!(d1.render.snap);
        assert_eq!(d1.render.size, d0.render.size, "size reused");
    }

    #[test]
    fn trim_and_extended_elements_parse_after_the_object_element() {
        let mut trim = Bits::default();
        trim.push(2, 1); // warp mode
        trim.push(2, 0);
        trim.push(2, 2); // custom trim
        for cfg in 0..TRIM_CONFIGS {
            if cfg == 0 {
                trim.push(1, 0); // not default
                trim.push(1, 0); // not disabled
                trim.push(5, 0b00111); // centre, surround, height
                trim.push(4, 0); // +6
                trim.push(4, 6); // -3
                trim.push(4, 14); // -15
            } else if cfg == 1 {
                trim.push(1, 0);
                trim.push(1, 0);
                trim.push(5, 0b11000); // both balances
                trim.push(1, 1);
                trim.push(4, 15); // +1.0
                trim.push(1, 0);
                trim.push(4, 0); // -1/16
            } else {
                trim.push(1, 1); // default
            }
        }
        trim.push(1, 1); // per object disable
        trim.push(1, 0);
        trim.push(1, 1);
        trim.push(1, 0);

        let mut ext = Bits::default();
        ext.push(1, 1); // divergence block
        // object 0 (bed) and object 2 (inactive) read nothing; object 1: table idx 3 -> 1.0
        ext.push(1, 1);
        ext.push(2, 0);
        ext.push(2, 3);
        ext.push(1, 1); // ext precision block
        ext.push(1, 1);
        ext.push(3, 0b101); // x and z
        ext.push(2, 1); // +2
        ext.push(2, 3); // -2

        let bytes = payload(
            3,
            false,
            &[
                (ELEMENT_OBJECT, object_element_body()),
                (ELEMENT_TRIM, trim),
                (ELEMENT_EXTENDED_OBJECT, ext),
            ],
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert_eq!(oamd.elements.len(), 3);
        assert!(
            oamd.elements
                .iter()
                .all(|e| e.padding_zero && e.padding_bits < 8)
        );
        let t = oamd.trim_element().unwrap();
        assert_eq!(t.warp_mode, 1);
        assert_eq!(t.configs.len(), TRIM_CONFIGS);
        assert_eq!(t.configs[0].centre_db, Some(6.0));
        assert_eq!(t.configs[0].surround_db, Some(-3.0));
        assert_eq!(t.configs[0].height_db, Some(-15.0));
        assert_eq!(
            t.configs[1].balance_top_bottom,
            Some(Balance {
                sign: 1,
                amount: 1.0
            })
        );
        assert_eq!(
            t.configs[1].balance_listener,
            Some(Balance {
                sign: -1,
                amount: 1.0 / 16.0
            })
        );
        assert!(t.configs[2].default_trim);
        assert_eq!(t.disable_per_object, Some(vec![false, true, false]));
        let x = oamd.extended_object_element().unwrap();
        assert_eq!(x.divergence.as_ref().unwrap()[1][0], 1.0);
        assert_eq!(x.divergence.as_ref().unwrap()[0][0], 0.0);
        assert_eq!(x.ext_precision.as_ref().unwrap()[1][0], [2, 0, -2]);
        let pos = oamd.object_element().unwrap().objects[1][0]
            .render
            .position(x.ext_precision.as_ref().unwrap()[1][0]);
        assert!((pos[0] - (31.0 / 62.0 + 2.0 / 310.0)).abs() < 1e-6);
        assert!((pos[2] - (1.0 - 2.0 / 75.0)).abs() < 1e-6);
    }

    /// `ext_prec_pos_presence[2]` is x, which makes x bit 0. The other way round
    /// puts 1 762 of 4 052 positions of a real stream outside the room and adds
    /// eight times the jitter on z; this way round none, and it agrees with
    /// `truehdd`. A symmetric pattern such as 0b101 cannot tell them apart, which
    /// is how the wrong reading passed the test above.
    #[test]
    fn the_extended_precision_presence_bits_name_x_first_from_the_bottom() {
        for (presence, values, expected) in [
            (0b001u64, &[1u64][..], [2i8, 0, 0]),
            (0b010, &[1][..], [0, 2, 0]),
            (0b100, &[1][..], [0, 0, 2]),
            (0b011, &[1, 3][..], [2, -2, 0]),
            (0b110, &[1, 3][..], [0, 2, -2]),
        ] {
            let mut ext = Bits::default();
            ext.push(1, 0); // no divergence block
            ext.push(1, 1); // ext precision block
            ext.push(1, 1); // object 1 has some; 0 is a bed and 2 inactive
            ext.push(3, presence);
            for &v in values {
                ext.push(2, v);
            }
            let bytes = payload(
                3,
                false,
                &[
                    (ELEMENT_OBJECT, object_element_body()),
                    (ELEMENT_EXTENDED_OBJECT, ext),
                ],
            );
            let oamd = Oamd::parse(&bytes).unwrap();
            let x = oamd.extended_object_element().unwrap();
            assert_eq!(
                x.ext_precision.as_ref().unwrap()[1][0],
                expected,
                "presence {presence:03b}"
            );
        }
    }

    /// Table 11b, object by object: the ring of every object and the count
    /// of every format, SR15.9.5.1 with its thirty included.
    #[test]
    fn every_intermediate_spatial_format_lists_its_objects_in_mulz_order() {
        let table: [(&str, &[&str]); 6] = [
            ("SR3.1.0.0", &["M1", "M2", "M3", "U1"]),
            (
                "SR5.3.0.0",
                &["M1", "M2", "M3", "M4", "M5", "U1", "U2", "U3"],
            ),
            (
                "SR7.3.0.0",
                &["M1", "M2", "M3", "M4", "M5", "M6", "M7", "U1", "U2", "U3"],
            ),
            (
                "SR9.5.0.0",
                &[
                    "M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8", "M9", "U1", "U2", "U3", "U4",
                    "U5",
                ],
            ),
            (
                "SR7.5.3.0",
                &[
                    "M1", "M2", "M3", "M4", "M5", "M6", "M7", "U1", "U2", "U3", "U4", "U5", "L1",
                    "L2", "L3",
                ],
            ),
            (
                "SR15.9.5.1",
                &[
                    "M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8", "M9", "M10", "M11", "M12",
                    "M13", "M14", "M15", "U1", "U2", "U3", "U4", "U5", "U6", "U7", "U8", "U9",
                    "L1", "L2", "L3", "L4", "L5", "Z1",
                ],
            ),
        ];
        for (index, (name, objects)) in table.iter().enumerate() {
            let rings = ISF_RINGS[index].unwrap_or_else(|| panic!("{name}"));
            let sr = format!("SR{}.{}.{}.{}", rings[0], rings[1], rings[2], rings[3]);
            assert_eq!(&sr, name);
            let names = isf_object_names(index as u8).unwrap();
            assert_eq!(names, *objects, "{name}");
            assert_eq!(Some(names.len()), ISF_OBJECTS[index], "{name}");
        }
        assert_eq!(ISF_RINGS[6], None);
        assert_eq!(ISF_RINGS[7], None);
        assert_eq!(isf_object_names(6), None);
        assert_eq!(isf_object_names(7), None);
    }

    /// The thirty objects of SR15.9.5.1 are a programme of the payload: the
    /// count of objects is what the program assignment declares, whatever
    /// presentation could carry them.
    #[test]
    fn a_programme_of_thirty_isf_objects_parses() {
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 30); // 31 objects
        w.push(1, 0); // not dynamic objects only
        w.push(4, 0b0110); // dynamic objects, ISF, no beds
        w.push(3, 5); // SR15.9.5.1
        w.push(5, 0); // one dynamic object
        w.push(1, 0); // no alternate data
        w.push(4, 0); // no elements
        let oamd = Oamd::parse(&w.finish()).unwrap();
        let p = &oamd.program;
        assert_eq!(p.isf_index, Some(5));
        assert_eq!(p.isf_objects(), 30);
        assert_eq!(p.dynamic_objects, 1);
        assert_eq!(p.objects(), 31);
        assert_eq!(p.bed_or_isf_objects(), 30);
        assert_eq!(isf_object_names(5).map(|n| n.len()), Some(30));
    }

    #[test]
    fn bed_and_isf_programs_are_counted() {
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 17); // 18 objects
        w.push(1, 0); // not dyn only
        w.push(4, 0b0111); // dynamic, ISF, beds
        w.push(1, 1); // distribute
        w.push(1, 1); // multiple beds
        w.push(3, 0); // two instances
        w.push(1, 0); // not lfe only
        w.push(1, 1); // standard
        w.push(10, 0b00_0000_1111); // L R C LFE Ls Rs
        w.push(1, 0);
        w.push(1, 0); // non standard
        w.push(17, 0b1_0000_0000_0000_0011); // L R LFE2
        w.push(3, 0); // ISF SR3.1.0.0 -> 4 objects
        w.push(5, 4); // 5 dynamic objects
        w.push(1, 0); // no alternate data
        w.push(4, 0); // no elements
        let oamd = Oamd::parse(&w.finish()).unwrap();
        let p = &oamd.program;
        assert!(!p.dyn_object_only && p.bed_chan_distribute);
        assert_eq!(p.beds.len(), 2);
        assert_eq!(
            p.beds[0].channels,
            vec![
                BedChannel::L,
                BedChannel::R,
                BedChannel::C,
                BedChannel::LFE,
                BedChannel::Ls,
                BedChannel::Rs
            ]
        );
        assert_eq!(
            p.beds[1].channels,
            vec![BedChannel::L, BedChannel::R, BedChannel::LFE2]
        );
        assert_eq!(p.isf_index, Some(0));
        assert_eq!(p.isf_objects(), 4);
        assert_eq!(p.dynamic_objects, 5);
        assert_eq!(p.objects(), 18);
        assert_eq!(p.bed_or_isf_objects(), 13);
    }

    /// Tables 23 and 25 of TS 103 420, written out again rather than read from
    /// the constants they pin.
    ///
    /// A mutation pass over this crate found both of them unguarded: changing
    /// the first `sample_offset` from 8 to 9, or the first `ramp_duration` from
    /// 32 to 33, left every test passing. They are transcribed numbers with no
    /// structure to check them against, which is exactly the kind of constant a
    /// typo survives in -- and both reach the timing of every metadata update.
    #[test]
    fn the_timing_tables_are_the_ones_the_clauses_print() {
        // Table 23: value of sample_offset, by sample_offset_idx
        assert_eq!(SAMPLE_OFFSET, [8, 16, 18, 24]);
        // Table 25: value of ramp_duration, by ramp_duration_idx
        assert_eq!(
            RAMP_DURATION,
            [
                32, 64, 128, 256, 320, 480, 1000, 1001, 1024, 1600, 1601, 1602, 1920, 2000, 2002,
                2048,
            ]
        );
        // clause 5.6.2.9 puts ramp_duration_bits in [0, 2047], and the last
        // entry of table 25 is 2048 -- so the index reaches one duration the
        // explicit field cannot express, which is presumably what it is for.
        // Every other entry is reachable both ways.
        assert_eq!(
            RAMP_DURATION
                .iter()
                .filter(|d| **d > 2047)
                .copied()
                .collect::<Vec<_>>(),
            [2048]
        );
        // clause 5.6.2.3: sample_offset is in the range [0, 31]
        assert!(SAMPLE_OFFSET.iter().all(|o| *o <= 31));
    }

    #[test]
    fn size_and_count_violations_are_errors() {
        // object count that the program does not describe
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0); // 1 object
        w.push(1, 0);
        w.push(4, 0b0100); // dynamic objects only
        w.push(5, 1); // but two of them
        w.push(1, 0);
        w.push(4, 0);
        assert!(matches!(
            Oamd::parse(&w.finish()),
            Err(OamdError::Malformed(_))
        ));
        // past the payload and not all there, which is what cut short looks like
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0);
        w.push(1, 1);
        w.push(1, 0);
        w.push(1, 0);
        w.push(4, 1);
        w.push(4, ELEMENT_TRIM as u64);
        w.push(4, 15);
        w.push(1, 0); // 16 bytes
        assert!(matches!(
            Oamd::parse(&w.finish()),
            Err(OamdError::Malformed(_))
        ));
        // truncated payload
        assert!(matches!(Oamd::parse(&[0x80]), Err(OamdError::Bits(_))));
    }

    /// The start of a one-object payload with `elements` elements, up to the
    /// first element's size field, which declares 16 bytes.
    fn declaring_sixteen_bytes(elements: u64) -> Bits {
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0);
        w.push(1, 1);
        w.push(1, 0);
        w.push(1, 0);
        w.push(4, elements);
        w.push(4, ELEMENT_TRIM as u64);
        w.push(4, 15);
        w.push(1, 0);
        w
    }

    /// A trim element for one object, without its padding.
    fn push_trim_body(w: &mut Bits) {
        w.push(1, 0); // b_discard_unknown_element
        w.push(2, 1); // warp_mode
        w.push(2, 0);
        w.push(2, 0); // global_trim_mode
        w.push(1, 0); // b_disable_trim_per_obj
    }

    /// Encoders write the first payload of a segment with the size of some other
    /// payload's element. Seven of 144 TrueHD Atmos titles declare more than the
    /// payload holds, and one less. The element is complete and is
    /// read; only the size is wrong, and it is flagged.
    #[test]
    fn a_last_element_declaring_more_than_the_payload_holds_is_read_and_flagged() {
        let mut w = declaring_sixteen_bytes(1);
        push_trim_body(&mut w);
        let oamd = Oamd::parse(&w.finish()).expect("the element is all there");
        let e = &oamd.elements[0];
        assert_eq!(e.size_bytes, 16);
        assert!(!e.size_ok, "the declared size is wrong and must say so");
        assert_eq!(oamd.trim_element().map(|t| t.warp_mode), Some(1));
    }

    /// The size is only forgiven where the element shows it is all there: its syntax
    /// reaches the end of the payload, with less than a byte of zero fill left. A
    /// payload that goes on past the element, or an element with no syntax to ask, is
    /// what a payload with a damaged size or a missing end looks like.
    #[test]
    fn an_overrunning_last_element_has_to_end_at_the_end_of_the_payload() {
        let runs_past = |w: Bits| match Oamd::parse(&w.finish()) {
            Err(OamdError::Malformed(m)) => assert!(m.contains("runs past the payload"), "{m}"),
            other => panic!("not refused: {other:?}"),
        };
        let mut w = declaring_sixteen_bytes(1);
        push_trim_body(&mut w);
        w.push(8, 0); // a whole byte past the element
        runs_past(w);

        let mut w = declaring_sixteen_bytes(1);
        push_trim_body(&mut w);
        w.push(1, 1); // less than a byte, and not zero
        runs_past(w);

        // an element of an id nobody reads
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0);
        w.push(1, 1);
        w.push(1, 0);
        w.push(1, 0);
        w.push(4, 1);
        w.push(4, 9);
        w.push(4, 15);
        w.push(1, 0);
        w.push(1, 0);
        w.push(7, 0);
        runs_past(w);
    }

    /// A failure with a reason of its own keeps it, whatever the size says:
    /// here an object element of 16 bytes past the payload whose
    /// `sample_offset_code` is the reserved 3.
    #[test]
    fn an_overrunning_element_keeps_the_reason_it_was_refused() {
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0);
        w.push(1, 1);
        w.push(1, 0);
        w.push(1, 0);
        w.push(4, 1);
        w.push(4, u64::from(ELEMENT_OBJECT));
        w.push(4, 15);
        w.push(1, 0);
        w.push(1, 0); // discard flag
        w.push(2, 3); // sample_offset_code
        match Oamd::parse(&w.finish()) {
            Err(OamdError::Malformed(m)) => {
                assert!(m.contains("reserved sample_offset_code"), "{m}");
            }
            other => panic!("not refused: {other:?}"),
        }
    }

    /// An extended object element with no object element before it has
    /// nothing to be read against: it is kept as its bytes, and one that runs
    /// past the payload is refused as any element without a syntax is.
    #[test]
    fn an_extended_element_before_the_object_element_is_kept_unread() {
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 0);
        w.push(1, 1);
        w.push(1, 0);
        w.push(1, 0);
        w.push(4, 1);
        w.push(4, ELEMENT_EXTENDED_OBJECT as u64);
        w.push(4, 0); // one byte
        w.push(1, 0);
        w.push(1, 0); // discard flag
        w.push(7, 0b101_0000);
        let oamd = Oamd::parse(&w.finish()).unwrap();
        assert_eq!(
            oamd.elements[0].element,
            Element::Unknown(vec![0b1010_0000])
        );
        assert!(oamd.extended_object_element().is_none());
    }

    /// An element with another after it has to be right about its size, because
    /// the next one starts where it ends. There is no reading past that.
    #[test]
    fn an_element_with_another_after_it_may_not_declare_more_than_the_payload_holds() {
        let mut w = declaring_sixteen_bytes(2);
        push_trim_body(&mut w);
        assert!(matches!(
            Oamd::parse(&w.finish()),
            Err(OamdError::Malformed(_))
        ));
    }

    #[test]
    fn an_element_that_overruns_its_size_still_parses() {
        // The object element declares 4 bytes but needs more (as the first payload of
        // one commercial stream does); it is parsed to its real end and flagged.
        let body = object_element_body();
        let mut w = Bits::default();
        w.push(2, 0);
        w.push(5, 2); // 3 objects
        w.push(1, 1);
        w.push(1, 1);
        w.push(1, 0);
        w.push(4, 1);
        w.push(4, u64::from(ELEMENT_OBJECT));
        w.push(4, 3); // 4 bytes
        w.push(1, 0);
        w.push(1, 0); // discard flag
        w.append(&body);
        let oamd = Oamd::parse(&w.finish()).unwrap();
        let e = &oamd.elements[0];
        assert!(!e.size_ok);
        assert_eq!(e.size_bytes, 4);
        assert_eq!(e.padding_bits, 0);
        assert!(oamd.padding_bits < 8 && oamd.padding_zero);
        assert_eq!(oamd.object_element().unwrap().objects.len(), 3);
    }

    // -----------------------------------------------------------------------
    // Round 7, P3, stop 1: what a payload carries that nothing reads, and the
    // reserved codes that are still given a value or not marked.
    //
    // Every payload below is written bit by bit from the syntax of TS 103 420
    // V1.2.1 clause 5.5 (no `oadec-synth`); the tests that were red
    // (ignored) in stop 1 run now.

    /// One element for [`payload_of`]: its `oa_element_id_idx`, the
    /// `alternate_object_data_id_idx` written when the payload declares
    /// alternates, `b_discard_unknown_element`, the body, and the bits that
    /// follow the body inside the declared size (then zeros to the byte).
    struct El {
        id: u8,
        alternate: u64,
        discard: bool,
        body: Bits,
        padding: Bits,
    }

    fn el(id: u8, body: Bits) -> El {
        El {
            id,
            alternate: 0,
            discard: false,
            body,
            padding: Bits::default(),
        }
    }

    /// Clause 5.5.2 with the program of [`payload`] (dynamic objects only,
    /// with an LFE) and the elements of clause 5.5.4 as given, `trailing`
    /// after the last one and zeros to the byte.
    fn payload_of(object_count: u64, alternate: bool, elements: &[El], trailing: &Bits) -> Vec<u8> {
        let mut w = Bits::default();
        w.push(2, 0); // oa_md_version_bits
        w.push(5, object_count - 1); // object_count_bits
        w.push(1, 1); // b_dyn_object_only_program
        w.push(1, 1); // b_lfe_present
        w.push(1, u64::from(alternate)); // b_alternate_object_data_present
        w.push(4, elements.len() as u64); // oa_element_count_bits
        for e in elements {
            let inner = usize::from(alternate) * 4 + 1 + e.body.len + e.padding.len;
            let size = inner.div_ceil(8);
            w.push(4, u64::from(e.id)); // oa_element_id_idx
            w.push(4, size as u64 - 1); // oa_element_size_bits, one group
            w.push(1, 0); // b_read_more
            if alternate {
                w.push(4, e.alternate); // alternate_object_data_id_idx
            }
            w.push(1, u64::from(e.discard)); // b_discard_unknown_element
            w.append(&e.body);
            w.append(&e.padding);
            for _ in inner..size * 8 {
                w.push(1, 0);
            }
        }
        w.append(trailing);
        w.finish()
    }

    fn unread(
        index: usize,
        id: u8,
        size_bytes: usize,
        alternate_id: Option<u8>,
        discard_unknown: bool,
    ) -> UnreadElement {
        UnreadElement {
            index,
            id,
            size_bytes,
            alternate_id,
            discard_unknown,
        }
    }

    /// Clause 5.5.13 for the three objects of [`object_element_body`]:
    /// `b_obj_div_block` 0 and `b_ext_prec_pos_block` 0.
    fn empty_extended_body() -> Bits {
        let mut b = Bits::default();
        b.push(1, 0);
        b.push(1, 0);
        b
    }

    /// Clause 5.5.12 for three objects: `warp_mode` 1, the two `reserved`
    /// bits, `global_trim_mode`, and for mode 2 the nine configurations,
    /// the first with `trim_balance_presence[]` = `presence` and its codes in
    /// syntax order, the other eight `b_default_trim`; then
    /// `b_disable_trim_per_obj` 0.
    fn trim_body(reserved: u64, global_trim_mode: u64, presence: u64, codes: &[u64]) -> Bits {
        let mut t = Bits::default();
        t.push(2, 1); // warp_mode
        t.push(2, reserved); // reserved
        t.push(2, global_trim_mode); // global_trim_mode
        if global_trim_mode == 2 {
            t.push(1, 0); // b_default_trim
            t.push(1, 0); // b_disable_trim
            t.push(5, presence); // trim_balance_presence[]
            for &c in codes {
                t.push(4, c);
            }
            for _ in 1..TRIM_CONFIGS {
                t.push(1, 1); // b_default_trim
            }
        }
        t.push(1, 0); // b_disable_trim_per_obj
        t
    }

    /// Bits of a raw body: `n` bits of `value`.
    fn raw(n: usize, value: u64) -> Bits {
        let mut b = Bits::default();
        b.push(n, value);
        b
    }

    /// The negative control of every test below: an object, a trim and an
    /// extended object element, each once, all fill zero. Nothing is unread.
    #[test]
    fn a_payload_read_in_full_has_nothing_unread() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_TRIM, trim_body(0, 0, 0, &[])),
                el(ELEMENT_EXTENDED_OBJECT, empty_extended_body()),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(matches!(
            oamd.elements[2].element,
            Element::ExtendedObject(_)
        ));
        assert!(oamd.unread_elements().is_empty());
        assert!(oamd.reserved_values().is_empty());
    }

    /// Table 26 reserves id 3. Its 15 bits after the discard flag make two
    /// bytes; the element is listed with its size and its discard flag.
    #[test]
    fn unknown_element_id_3_is_listed_with_its_size_and_discard_flag() {
        let mut three = el(3, raw(15, 0x2A5A));
        three.discard = true;
        let bytes = payload_of(
            3,
            false,
            &[el(ELEMENT_OBJECT, object_element_body()), three],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        // the 15 bits 010 1010 0101 1010, the last byte filled from the top
        assert_eq!(oamd.elements[1].element, Element::Unknown(vec![0x54, 0xB4]));
        let u = oamd.unread_elements();
        assert_eq!(u.unknown, vec![unread(1, 3, 2, None, true)]);
        assert!(u.unread_extended.is_empty() && u.repeated.is_empty());
        assert!(u.alternate_ids.is_empty() && u.nonzero_padding.is_empty());
    }

    /// Every id table 26 reserves, each alone after the object element.
    #[test]
    fn unknown_ids_0_4_6_to_15_are_each_listed() {
        for id in [0u8, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
            let bytes = payload_of(
                3,
                false,
                &[el(ELEMENT_OBJECT, object_element_body()), el(id, raw(7, 0))],
                &Bits::default(),
            );
            let oamd = Oamd::parse(&bytes).unwrap();
            assert_eq!(
                oamd.unread_elements().unknown,
                vec![unread(1, id, 1, None, false)],
                "id {id}"
            );
        }
    }

    /// Clause 5.5.13 reads an extended object element against an object
    /// element; one before any is kept as its bytes, and is unread (not an
    /// unknown id: 5 has a syntax).
    #[test]
    fn an_extended_element_before_the_object_element_is_listed_as_unread() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_EXTENDED_OBJECT, empty_extended_body()),
                el(ELEMENT_OBJECT, object_element_body()),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(matches!(oamd.elements[0].element, Element::Unknown(_)));
        let u = oamd.unread_elements();
        assert_eq!(u.unread_extended, vec![unread(0, 5, 1, None, false)]);
        assert!(u.unknown.is_empty() && u.repeated.is_empty());
    }

    /// Two object elements without alternate ids: the second is an alternate
    /// set the standard does not describe, and the extended object element
    /// after it has none it can be read against.
    #[test]
    fn an_extended_element_after_a_second_object_element_is_listed_as_unread() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_EXTENDED_OBJECT, empty_extended_body()),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(matches!(oamd.elements[2].element, Element::Unknown(_)));
        let u = oamd.unread_elements();
        assert_eq!(u.repeated, vec![unread(1, 1, 11, None, false)]);
        assert_eq!(u.unread_extended, vec![unread(2, 5, 1, None, false)]);
        assert!(u.unknown.is_empty());
    }

    /// A second trim element is parsed and nothing reads it
    /// (`Oamd::trim_element` gives the first).
    #[test]
    fn a_second_trim_element_is_listed_as_repeated() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_TRIM, trim_body(0, 0, 0, &[])),
                el(ELEMENT_TRIM, trim_body(0, 1, 0, &[])),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert_eq!(oamd.trim_element().unwrap().global_trim_mode, 0);
        assert_eq!(
            oamd.unread_elements().repeated,
            vec![unread(2, 2, 1, None, false)]
        );
    }

    /// Table 27 defines `alternate_object_data_id_idx` 0 alone. The first
    /// object element is read whatever its alternate id, and one of 1 is
    /// listed: it stands in for default data the payload does not carry.
    #[test]
    fn alternate_id_1_on_the_first_object_element_is_listed() {
        let mut object = el(ELEMENT_OBJECT, object_element_body());
        object.alternate = 1;
        let bytes = payload_of(3, true, &[object], &Bits::default());
        let oamd = Oamd::parse(&bytes).unwrap();
        assert_eq!(oamd.elements[0].alternate_id, Some(1));
        let u = oamd.unread_elements();
        // 4 alternate bits + 1 + 80 body bits: 11 bytes
        assert_eq!(u.alternate_ids, vec![unread(0, 1, 11, Some(1), false)]);
        assert!(u.repeated.is_empty());
    }

    /// The padding of clause 5.5.4 inside an element's declared size, one
    /// byte of it 0x01.
    #[test]
    fn non_zero_element_padding_is_listed() {
        let mut object = el(ELEMENT_OBJECT, object_element_body());
        object.padding = raw(8, 0x01);
        let bytes = payload_of(3, false, &[object], &Bits::default());
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(!oamd.elements[0].padding_zero);
        // 1 + 80 + 8 bits: 12 bytes
        assert_eq!(
            oamd.unread_elements().nonzero_padding,
            vec![unread(0, 1, 12, None, false)]
        );
    }

    /// The padding of clause 5.5.2 after the last element, a byte 0x80.
    #[test]
    fn non_zero_trailing_padding_is_flagged() {
        let bytes = payload_of(
            3,
            false,
            &[el(ELEMENT_OBJECT, object_element_body())],
            &raw(8, 0x80),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert!(!oamd.padding_zero);
        let u = oamd.unread_elements();
        assert!(u.nonzero_trailing_padding);
        assert!(u.nonzero_padding.is_empty());
    }

    /// Clause 5.5.12: two `reserved` bits after `warp_mode`, here 0b01. The
    /// parser skips them today.
    #[test]
    fn non_zero_trim_reserved_bits_are_counted() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_TRIM, trim_body(0b01, 0, 0, &[])),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        assert_eq!(oamd.trim_element().unwrap().warp_mode, 1);
        assert_eq!(oamd.unread_elements().nonzero_trim_reserved, 1);
    }

    /// The trim configuration of a payload with one custom configuration
    /// carrying `presence` and `codes`.
    fn custom_trim(presence: u64, codes: &[u64]) -> (TrimConfig, ReservedValues) {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_TRIM, trim_body(0, 2, presence, codes)),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        let t = oamd.trim_element().unwrap();
        assert_eq!(t.configs.len(), TRIM_CONFIGS);
        assert!(t.configs[1..].iter().all(|c| c.default_trim));
        (t.configs[0], oamd.reserved_values())
    }

    /// Table 36 reserves `trim_surround` 0 to 3. Option B (K3): such a code
    /// gives no value, is kept, and is counted; code 4 is -0.75 dB.
    /// `trim_balance_presence[3]` is surround, bit 1 of the five.
    #[test]
    fn reserved_trim_surround_codes_give_no_value() {
        for code in 0..4u8 {
            let (c, reserved) = custom_trim(0b00010, &[u64::from(code)]);
            assert_eq!(c.surround_db, None, "code {code}");
            assert_eq!(c.surround_reserved, Some(code), "code {code}");
            assert_eq!(reserved.trim_codes, 1, "code {code}");
        }
        let (c, reserved) = custom_trim(0b00010, &[4]);
        assert_eq!(c.surround_db, Some(-0.75));
        assert_eq!(c.surround_reserved, None);
        assert_eq!(reserved.trim_codes, 0);
    }

    /// Table 37 reserves `trim_height` 0 to 3, as table 36 does surround.
    /// `trim_balance_presence[2]` is height, bit 2 of the five.
    #[test]
    fn reserved_trim_height_codes_give_no_value() {
        for code in 0..4u8 {
            let (c, reserved) = custom_trim(0b00100, &[u64::from(code)]);
            assert_eq!(c.height_db, None, "code {code}");
            assert_eq!(c.height_reserved, Some(code), "code {code}");
            assert_eq!(reserved.trim_codes, 1, "code {code}");
        }
        let (c, reserved) = custom_trim(0b00100, &[4]);
        assert_eq!(c.height_db, Some(-0.75));
        assert_eq!(c.height_reserved, None);
        assert_eq!(reserved.trim_codes, 0);
    }

    /// Negative control: table 35 gives `trim_centre` 0 to 3 the values +6,
    /// +3, +1.5 and +0.75 dB; none of them is reserved, and none is counted.
    /// `trim_balance_presence[4]` is centre, bit 0 of the five.
    #[test]
    fn centre_codes_0_to_3_keep_their_values() {
        for (code, db) in [(0u64, 6.0f32), (1, 3.0), (2, 1.5), (3, 0.75)] {
            let (c, reserved) = custom_trim(0b00001, &[code]);
            assert_eq!(c.centre_db, Some(db), "code {code}");
            assert_eq!((c.surround_db, c.height_db), (None, None));
            assert_eq!((c.surround_reserved, c.height_reserved), (None, None));
            assert!(reserved.is_empty(), "code {code}");
        }
    }

    /// Table 33 reserves `global_trim_mode` 3. The syntax reads no
    /// configurations for it; the mode is kept and counted.
    #[test]
    fn global_trim_mode_3_is_marked() {
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_TRIM, trim_body(0, 3, 0, &[])),
            ],
            &Bits::default(),
        );
        let oamd = Oamd::parse(&bytes).unwrap();
        let t = oamd.trim_element().unwrap();
        assert_eq!(t.global_trim_mode, 3);
        assert!(t.configs.is_empty());
        assert_eq!(oamd.reserved_values().global_trim_modes, 1);
    }

    /// The extended object element of [`object_element_body`]'s objects with
    /// the dynamic object's divergence coded with `object_div_mode` 2 and
    /// `code` (objects 0, a bed, and 2, inactive, read nothing).
    fn divergence_code(code: u64) -> Oamd {
        let mut ext = Bits::default();
        ext.push(1, 1); // b_obj_div_block
        ext.push(1, 1); // b_object_divergence
        ext.push(2, 2); // object_div_mode
        ext.push(6, code); // object_div_code
        ext.push(1, 0); // b_ext_prec_pos_block
        let bytes = payload_of(
            3,
            false,
            &[
                el(ELEMENT_OBJECT, object_element_body()),
                el(ELEMENT_EXTENDED_OBJECT, ext),
            ],
            &Bits::default(),
        );
        Oamd::parse(&bytes).unwrap()
    }

    /// Table 42 reserves `object_div_code` 0. It reads as no divergence (0)
    /// as it does today, and is counted; code 2 is 0.004026 and is not (code
    /// 1 is a divergence of 0; PDF page 53).
    #[test]
    fn object_div_code_0_is_marked() {
        let oamd = divergence_code(0);
        let x = oamd.extended_object_element().unwrap();
        assert_eq!(x.divergence.as_ref().unwrap()[1][0], 0.0);
        assert!(x.reserved_divergence.is_empty(), "mode 2 is not mode 3");
        assert_eq!(oamd.reserved_values().divergence_codes, 1);

        let oamd = divergence_code(2);
        let x = oamd.extended_object_element().unwrap();
        assert_eq!(x.divergence.as_ref().unwrap()[1][0], 0.004026);
        assert_eq!(oamd.reserved_values().divergence_codes, 0);
    }

    /// Table 20 reserves `zone_constraints_idx` 6 and 7. The parser keeps the
    /// index; `reserved_values` counts the update.
    #[test]
    fn zone_6_counts_as_reserved_value() {
        for zone in [6u8, 7] {
            let bytes = payload_of(
                3,
                false,
                &[el(
                    ELEMENT_OBJECT,
                    object_element_body_with_zone(u64::from(zone)),
                )],
                &Bits::default(),
            );
            let oamd = Oamd::parse(&bytes).unwrap();
            let o = oamd.object_element().unwrap();
            assert_eq!(o.objects[1][0].render.zone_constraints, zone);
            assert_eq!(oamd.reserved_values().zones, 1, "zone {zone}");
        }
    }

    /// One object with two blocks: at the codes `first`, then `next`.
    fn two_positions(first: [u64; 2], next: impl Fn(&mut Bits)) -> Oamd {
        let mut b = Bits::default();
        b.push(2, 0); // sample offset 0
        b.push(3, 1); // two blocks
        for _ in 0..2 {
            b.push(6, 0);
            b.push(2, 0);
        }
        b.push(1, 1); // no reserved bits
        b.push(1, 0); // the LFE, block 0: active, unity
        b.push(2, 0);
        b.push(1, 1);
        b.push(1, 0);
        b.push(1, 0); // block 1: reuse
        b.push(2, 2);
        b.push(1, 0);
        b.push(1, 0); // the object, block 0: active, unity
        b.push(2, 0);
        b.push(1, 1);
        b.push(6, first[0]);
        b.push(6, first[1]);
        b.push(1, 1);
        b.push(4, 0);
        b.push(1, 0); // no distance
        b.push(3, 0);
        b.push(1, 1);
        b.push(2, 0); // size 0
        b.push(1, 0);
        b.push(1, 0);
        b.push(1, 0);
        b.push(1, 0); // block 1: basic reuse, render mixed, position alone
        b.push(2, 2);
        b.push(2, 3);
        b.push(4, 0b0001);
        next(&mut b);
        b.push(1, 0); // no distance
        b.push(1, 0);
        b.push(1, 0);
        Oamd::parse(&payload(2, false, &[(ELEMENT_OBJECT, b)])).unwrap()
    }

    /// The position of the object in each of the two blocks.
    fn renders(oamd: &Oamd) -> [RenderInfo; 2] {
        let blocks = &oamd.object_element().unwrap().objects[1];
        [blocks[0].render, blocks[1].render]
    }

    /// Clauses 5.6.1.1.8 and 5.6.1.1.9 limit the position, code / 62 and the
    /// extended step together, to 1, and not the code to 62: 63 with a step
    /// back is still at the wall, where 62 with it is not. A differential
    /// position (5.6.1.1.12) starts from the code as it was sent.
    #[test]
    fn r19_a_position_code_of_63_is_limited_with_its_step_and_not_before() {
        let [wall, back] = renders(&two_positions([63, 63], |b| {
            b.push(1, 1); // differential
            b.push(3, 0b111); // -1
            b.push(3, 0b110); // -2
            b.push(3, 0);
        }));
        assert_eq!(wall.position_code, [63, 63, 0]);
        assert_eq!(wall.position([0; 3]), [1.0, 1.0, 0.0]);
        assert_eq!(wall.position([-1, -2, 0]), [1.0, 1.0, 0.0]);
        assert_eq!(back.position([0; 3]), [1.0, 61.0 / 62.0, 0.0]);
        let [at_62, _] = renders(&two_positions([62, 62], |b| {
            b.push(1, 0);
            b.push(17, 0);
        }));
        let [x, y, _] = at_62.position([-1, -2, 0]);
        assert!(x < 0.997 && y < 0.994, "{x} {y}");
    }

    /// 63 is past the wall on either axis: it is counted, once per update, and
    /// 62 is not.
    #[test]
    fn r19_a_position_code_of_63_is_counted() {
        for (code, count) in [([63, 0], 1), ([0, 63], 1), ([63, 63], 1), ([62, 62], 0)] {
            let oamd = two_positions(code, |b| {
                b.push(1, 0); // absolute, 0 and 0
                b.push(17, 0);
            });
            let reserved = oamd.reserved_values();
            assert_eq!(reserved.positions, count, "{code:?}");
            assert_eq!(reserved.is_empty(), count == 0, "{code:?}");
        }
    }
}
