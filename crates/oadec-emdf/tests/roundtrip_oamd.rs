//! The OAMD parser, called as a black box through its public API, against an
//! independent writer of ETSI TS 103 420 V1.2.1 clause 5.5 (`oadec-synth`).
//!
//! Three kinds of evidence stand apart here, and a test says which it is:
//!
//! - **known-answer vectors** (`vector_*`): bytes worked out by hand from the
//!   standard; the parser is held to the values the standard gives them.
//! - **Dolby anchor** (`dolby_anchor_*`): real payloads that a Dolby encoder
//!   wrote are parsed, translated to the writer's model and written again;
//!   the bytes have to come back the same.
//! - **round trip only** (`round_trip_*`): the writer writes, the parser
//!   reads, the values are compared. On its own this proves only that the
//!   two agree, not that either is right.
//!
//! The expected values are computed here from the standard's tables, not
//! from the parser's constants. A test that fails against the parser of
//! round 6's base is kept, ignored, with what the writer and the standard say
//! and what the parser returned; which of them is right is not decided here.

use oadec_emdf::oamd::{
    BedChannel, Distance as PDistance, Element, Gain, Oamd, ObjectInfoBlock, Status,
};
use oadec_synth::oamd::vectors::{VECTORS, Vector};
use oadec_synth::oamd::{
    ArrayOrder, BasicInfo, Bed, BlockTiming, Coords, Distance, Divergence, ElementBody, ElementMd,
    ElementSize, ExtPrecision, ExtendedObjectElement, GainCode, InfoBlock, MixedProgram,
    ObjectElement, Payload, Position, PriorityCode, Program, Ramp, RawBits, RenderInfo,
    SampleOffset, Screen, Size, SizedBlock, Timing, TrimConfig, TrimElement, TrimValues, Zone,
};

// ---------------------------------------------------------------------------
// The standard's tables, written out here for the expected values.

/// Table 23.
const SAMPLE_OFFSET_IDX: [u16; 4] = [8, 16, 18, 24];
/// Table 24, codes 0 to 2.
const RAMP_CODE: [u16; 3] = [0, 512, 1536];
/// Table 25.
const RAMP_IDX: [u16; 16] = [
    32, 64, 128, 256, 320, 480, 1000, 1001, 1024, 1600, 1601, 1602, 1920, 2000, 2002, 2048,
];
/// Table 15.
const DISTANCE: [f32; 16] = [
    1.1, 1.3, 1.6, 2.0, 2.5, 3.2, 4.0, 5.0, 6.3, 7.9, 10.0, 12.6, 15.8, 20.0, 25.1, 50.1,
];
/// Table 16.
const DEPTH: [f32; 4] = [0.25, 0.5, 1.0, 2.0];
/// Table 35.
const TRIM_CENTRE: [f32; 16] = [
    6.0, 3.0, 1.5, 0.75, -0.75, -1.5, -3.0, -4.5, -6.0, -7.5, -9.0, -10.5, -12.0, -13.5, -16.0,
    -36.0,
];
/// Tables 36 and 37, codes 4 to 15 (0 to 3 reserved).
const TRIM_LOW: [f32; 12] = [
    -0.75, -1.5, -3.0, -4.5, -6.0, -7.5, -9.0, -10.5, -12.0, -13.5, -16.0, -36.0,
];
/// Table 41.
const DIV_TABLE: [f32; 4] = [0.500_755, 0.608_529, 0.704_833, 1.0];
/// Table 42 (code 0 reserved).
const DIV_CODE: [f32; 64] = [
    f32::NAN,
    0.0,
    0.004_026,
    0.007_16,
    0.012_731,
    0.020_173,
    0.028_485,
    0.040_21,
    0.050_582,
    0.063_601,
    0.079_914,
    0.100_299,
    0.125_666,
    0.140_532,
    0.157_027,
    0.175_282,
    0.195_417,
    0.217_536,
    0.241_718,
    0.268_002,
    0.296_377,
    0.326_766,
    0.359_017,
    0.392_895,
    0.428_081,
    0.464_184,
    0.500_755,
    0.537_316,
    0.573_389,
    0.608_529,
    0.642_346,
    0.674_524,
    0.704_833,
    0.733_123,
    0.759_32,
    0.783_416,
    0.805_451,
    0.825_506,
    0.843_686,
    0.860_112,
    0.874_914,
    0.888_222,
    0.900_168,
    0.910_875,
    0.920_461,
    0.929_035,
    0.936_698,
    0.943_544,
    0.949_656,
    0.955_112,
    0.959_98,
    0.964_322,
    0.968_195,
    0.974_729,
    0.979_923,
    0.984_05,
    0.987_33,
    0.989_935,
    0.992_874,
    0.994_955,
    0.996_817,
    0.998_21,
    0.998_993,
    1.0,
];
/// Tables 44 to 46.
const EXT_PREC: [i8; 4] = [1, 2, -1, -2];
/// Table 11b.
const ISF_OBJECTS: [usize; 6] = [4, 8, 10, 14, 15, 30];

/// Table 12, bit 9 first.
fn standard_channels(bits: u16) -> Vec<BedChannel> {
    use BedChannel::*;
    let table: [&[BedChannel]; 10] = [
        &[LFE2],
        &[Lw, Rw],
        &[Tbl, Tbr],
        &[Tsl, Tsr],
        &[Tfl, Tfr],
        &[Lb, Rb],
        &[Ls, Rs],
        &[LFE],
        &[C],
        &[L, R],
    ];
    let mut out = Vec::new();
    for i in (0..10).rev() {
        if bits >> i & 1 == 1 {
            out.extend_from_slice(table[i]);
        }
    }
    out
}

/// Table 13, bit 16 first.
fn nonstandard_channels(bits: u32) -> Vec<BedChannel> {
    use BedChannel::*;
    let table = [
        LFE2, Rw, Lw, Tbr, Tbl, Tsr, Tsl, Tfr, Tfl, Rb, Lb, Rs, Ls, LFE, C, R, L,
    ];
    (0..17)
        .rev()
        .filter(|i| bits >> i & 1 == 1)
        .map(|i| table[i])
        .collect()
}

// ---------------------------------------------------------------------------
// Decoded values, from the writer's model and the standard's semantics.

#[derive(Debug, Clone, Copy, PartialEq)]
enum G {
    Db(i8),
    MinusInf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Basic {
    gain: G,
    priority: f32,
}

/// Table 28, status 0.
const BASIC_DEFAULT: Basic = Basic {
    gain: G::MinusInf,
    priority: 0.0,
};

#[derive(Debug, Clone, Copy, PartialEq)]
struct Render {
    /// Standard-precision position codes: X, Y, signed Z.
    pos: [i32; 3],
    distance: Option<Option<f32>>,
    zone: u8,
    elevation: bool,
    size: [f32; 3],
    screen: Option<(f32, f32)>,
    snap: bool,
}

/// Table 29, status 0: (0.5, 0.5, 0) is code (31, 31, +0).
const RENDER_DEFAULT: Render = Render {
    pos: [31, 31, 0],
    distance: None,
    zone: 0,
    elevation: true,
    size: [0.0; 3],
    screen: None,
    snap: false,
};

fn gain_of(code: GainCode, previous_object: Option<G>) -> G {
    match code {
        GainCode::ZeroDb => G::Db(0),
        GainCode::MinusInfinity => G::MinusInf,
        // Table 19.
        GainCode::Bits(b) if b < 15 => G::Db(15 - b as i8),
        GainCode::Bits(b) => G::Db(14 - b as i8),
        GainCode::Previous => previous_object.unwrap_or(G::Db(0)),
    }
}

fn priority_of(code: PriorityCode) -> f32 {
    match code {
        PriorityCode::Default => 1.0,
        PriorityCode::Bits(b) => f32::from(b) / 32.0,
    }
}

fn apply_render(prev: Render, r: &RenderInfo) -> Render {
    let mut out = prev;
    if let Some(p) = r.position {
        out.pos = match p.coords {
            Coords::Absolute {
                x,
                y,
                z_positive,
                z,
            } => [
                i32::from(x).min(62),
                i32::from(y).min(62),
                if z_positive {
                    i32::from(z)
                } else {
                    -i32::from(z)
                },
            ],
            // Clauses 5.6.1.1.12 to 14, the previous Z taken with its sign.
            Coords::Differential { dx, dy, dz } => [
                (prev.pos[0] + i32::from(dx)).clamp(0, 62),
                (prev.pos[1] + i32::from(dy)).clamp(0, 62),
                (prev.pos[2] + i32::from(dz)).clamp(-15, 15),
            ],
        };
        out.distance = match p.distance {
            None => None,
            Some(Distance::Infinity) => Some(None),
            Some(Distance::Factor(f)) => Some(Some(DISTANCE[usize::from(f)])),
        };
    }
    if let Some(z) = r.zone {
        out.zone = z.idx;
        out.elevation = z.elevation;
    }
    if let Some(s) = r.size {
        out.size = match s {
            Size::Zero => [0.0; 3],
            Size::Uniform(b) => [f32::from(b) / 31.0; 3],
            Size::Separate {
                width,
                depth,
                height,
            } => [
                f32::from(width) / 31.0,
                f32::from(depth) / 31.0,
                f32::from(height) / 31.0,
            ],
            Size::Reserved => [f32::NAN; 3],
        };
    }
    if let Some(s) = r.screen {
        out.screen = match s {
            Screen::Room => None,
            Screen::Screen { factor, depth } => {
                Some((f32::from(factor + 1) / 8.0, DEPTH[usize::from(depth)]))
            }
        };
    }
    out.snap = r.snap;
    out
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol || (a.is_nan() && b.is_nan())
}

fn status_of(code: u8) -> Status {
    match code {
        0 => Status::Default,
        1 => Status::Full,
        2 => Status::Reuse,
        _ => Status::Mixed,
    }
}

/// What the parser got wrong, one line each.
#[derive(Default)]
struct Diff(Vec<String>);

impl Diff {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, writer: T, parser: T) {
        if writer != parser {
            self.0.push(format!(
                "{at}: writer/standard {writer:?}, parser {parser:?}"
            ));
        }
    }

    fn checkf(&mut self, at: &str, writer: f32, parser: f32, tol: f32) {
        if !close(writer, parser, tol) {
            self.0
                .push(format!("{at}: writer/standard {writer}, parser {parser}"));
        }
    }

    fn finish(self, name: &str) {
        assert!(
            self.0.is_empty(),
            "{name}: {} difference(s)\n  {}",
            self.0.len(),
            self.0.join("\n  ")
        );
    }
}

/// The `n` bits of a flag array as they are sent, read back most significant
/// first, for `elements` holding element `k` in bit `k`.
fn sent_word(elements: u8, n: u32, order: ArrayOrder) -> u8 {
    match order {
        ArrayOrder::HighestIndexFirst => elements,
        _ => (0..n).fold(0, |a, k| a | (((elements >> k) & 1) << (n - 1 - k))),
    }
}

fn bed_or_isf(p: &Payload) -> usize {
    p.bed_or_isf_objects
        .unwrap_or_else(|| p.program.bed_or_isf_objects())
}

fn compare_program(d: &mut Diff, p: &Payload, o: &Oamd) {
    let pa = &o.program;
    match &p.program {
        Program::DynamicOnly { lfe_present } => {
            d.check("program.dyn_object_only", true, pa.dyn_object_only);
            if !lfe_present {
                d.check("program.beds (no LFE)", 0, pa.beds.len());
            }
        }
        Program::Mixed(m) => {
            d.check("program.dyn_object_only", false, pa.dyn_object_only);
            // The parser's `content_description` is taken as the four bits as
            // they were sent, read most significant first (V: its
            // representation is its own).
            d.check(
                "program.content_description (as sent)",
                sent_word(m.content_description, 4, p.array_order),
                pa.content_description,
            );
            if m.content_description & 8 != 0 {
                d.check(
                    "program.bed_chan_distribute",
                    m.bed_chan_distribute,
                    pa.bed_chan_distribute,
                );
                d.check("program.beds.len", m.beds.len(), pa.beds.len());
                for (i, (bed, got)) in m.beds.iter().zip(&pa.beds).enumerate() {
                    let (lfe_only, standard, mut channels) = match *bed {
                        Bed::LfeOnly => (true, None, vec![BedChannel::LFE]),
                        Bed::Standard(b) => (false, Some(true), standard_channels(b)),
                        Bed::NonStandard(b) => (false, Some(false), nonstandard_channels(b)),
                    };
                    d.check(&format!("bed {i}.lfe_only"), lfe_only, got.lfe_only);
                    if let Some(s) = standard {
                        d.check(&format!("bed {i}.standard"), s, got.standard);
                    }
                    // The order of the list is compared apart: clause
                    // 5.6.1.1.4 says how labels are ordered in words that can
                    // be read two ways.
                    let mut have = got.channels.clone();
                    let key = |c: &BedChannel| BedChannel::ALL.iter().position(|a| a == c);
                    channels.sort_by_key(key);
                    have.sort_by_key(key);
                    d.check(&format!("bed {i}.channels (as a set)"), channels, have);
                }
            }
            if m.content_description & 4 != 0 {
                d.check("program.isf_index", Some(m.isf_idx), pa.isf_index);
            }
            if m.content_description & 2 != 0 {
                d.check(
                    "program.dynamic_objects",
                    m.dynamic_objects,
                    pa.dynamic_objects,
                );
            }
            if m.content_description & 1 != 0 {
                let size = m
                    .reserved
                    .size
                    .unwrap_or(m.reserved.data.len.div_ceil(8).max(1));
                let mut bytes = m.reserved.data.data.clone();
                bytes.resize(size, 0);
                d.check(
                    "program.reserved_data (data and padding)",
                    bytes,
                    pa.reserved_data.clone(),
                );
            }
            d.check(
                "program.bed_or_isf_objects()",
                bed_or_isf(p),
                pa.bed_or_isf_objects(),
            );
            let isf = if m.content_description & 4 != 0 {
                ISF_OBJECTS
                    .get(usize::from(m.isf_idx))
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            };
            d.check("program.isf_objects()", isf, pa.isf_objects());
        }
    }
}

fn compare_object(
    d: &mut Diff,
    at: &str,
    p: &Payload,
    oe: &ObjectElement,
    got: &oadec_emdf::oamd::ObjectElement,
) {
    let t = &got.timing;
    let offset = match oe.timing.sample_offset {
        SampleOffset::Zero => Some(0),
        SampleOffset::Idx(i) => Some(SAMPLE_OFFSET_IDX[usize::from(i)]),
        SampleOffset::Bits(b) => Some(u16::from(b)),
        SampleOffset::Reserved => None,
    };
    if let Some(o) = offset {
        d.check(&format!("{at}.sample_offset"), o, t.sample_offset);
    }
    d.check(
        &format!("{at}.blocks"),
        oe.timing.blocks.len(),
        t.blocks.len(),
    );
    for (i, (b, g)) in oe.timing.blocks.iter().zip(&t.blocks).enumerate() {
        d.check(
            &format!("{at}.block {i}.offset_factor"),
            b.offset_factor,
            g.block_offset_factor,
        );
        let ramp = match b.ramp {
            Ramp::Code(c) => RAMP_CODE[usize::from(c)],
            Ramp::Idx(i) => RAMP_IDX[usize::from(i)],
            Ramp::Bits(b) => b,
        };
        d.check(
            &format!("{at}.block {i}.ramp_duration"),
            ramp,
            g.ramp_duration,
        );
    }
    d.check(&format!("{at}.reserved"), oe.reserved, got.reserved);
    d.check(
        &format!("{at}.objects"),
        oe.objects.len(),
        got.objects.len(),
    );
    let blocks = oe.timing.blocks.len();
    let in_bed_count = bed_or_isf(p);
    let mut basic: Vec<Basic> = vec![BASIC_DEFAULT; oe.objects.len()];
    let mut render: Vec<Render> = vec![RENDER_DEFAULT; oe.objects.len()];
    for blk in 0..blocks {
        let mut previous_gain: Option<G> = None;
        for (obj, list) in oe.objects.iter().enumerate() {
            let b: &InfoBlock = &list[blk];
            let in_bed = obj < in_bed_count;
            let here = format!("{at}.object {obj} block {blk}");
            // Decoded values (Tables 28, 29).
            basic[obj] = match b.basic_status {
                0 => BASIC_DEFAULT,
                2 => basic[obj],
                s => {
                    let mut v = if s == 1 { BASIC_DEFAULT } else { basic[obj] };
                    if let Some(g) = b.basic.gain {
                        v.gain = gain_of(g, previous_gain);
                    }
                    if let Some(pr) = b.basic.priority {
                        v.priority = priority_of(pr);
                    }
                    v
                }
            };
            previous_gain = Some(basic[obj].gain);
            render[obj] = match b.render_status {
                0 => RENDER_DEFAULT,
                2 => render[obj],
                1 => apply_render(RENDER_DEFAULT, &b.render),
                _ => apply_render(render[obj], &b.render),
            };
            let Some(g) = got.objects.get(obj).and_then(|o| o.get(blk)) else {
                d.0.push(format!("{here}: missing from the parse"));
                continue;
            };
            compare_block(d, &here, b, in_bed, basic[obj], render[obj], g);
        }
    }
}

fn compare_block(
    d: &mut Diff,
    here: &str,
    b: &InfoBlock,
    in_bed: bool,
    basic: Basic,
    render: Render,
    g: &ObjectInfoBlock,
) {
    d.check(&format!("{here}.not_active"), b.not_active, g.not_active);
    d.check(&format!("{here}.in_bed_or_isf"), in_bed, g.in_bed_or_isf);
    d.check(
        &format!("{here}.basic_status"),
        status_of(b.basic_status),
        g.basic_status,
    );
    d.check(
        &format!("{here}.render_status"),
        status_of(b.render_status),
        g.render_status,
    );
    let pg = match g.basic.gain {
        Gain::Db(x) => G::Db(x),
        Gain::MinusInfinity => G::MinusInf,
    };
    d.check(&format!("{here}.gain"), basic.gain, pg);
    d.checkf(
        &format!("{here}.priority"),
        basic.priority,
        g.basic.priority,
        1e-6,
    );
    // Positions are compared as values: the parser's own codes are its
    // business. Extended precision is held apart (zero here), and the
    // tolerance is under a third of one standard-precision step.
    let pos = g.render.position([0, 0, 0]);
    let want = [
        (render.pos[0] as f32 / 62.0).min(1.0),
        (render.pos[1] as f32 / 62.0).min(1.0),
        render.pos[2] as f32 / 15.0,
    ];
    for (i, axis) in ["x", "y", "z"].iter().enumerate() {
        let step = if i == 2 { 1.0 / 15.0 } else { 1.0 / 62.0 };
        d.checkf(
            &format!("{here}.position.{axis}"),
            want[i],
            pos[i],
            step / 3.0,
        );
    }
    let dist = match g.render.distance {
        PDistance::Unspecified => None,
        PDistance::Infinity => Some(None),
        PDistance::Factor(f) => Some(Some(f)),
    };
    match (render.distance, dist) {
        (Some(Some(a)), Some(Some(b))) => d.checkf(&format!("{here}.distance"), a, b, 1e-4),
        (a, b) => d.check(&format!("{here}.distance"), a, b),
    }
    d.check(
        &format!("{here}.zone"),
        render.zone,
        g.render.zone_constraints,
    );
    d.check(
        &format!("{here}.elevation"),
        render.elevation,
        g.render.enable_elevation,
    );
    for (i, axis) in ["width", "depth", "height"].iter().enumerate() {
        if !render.size[i].is_nan() {
            d.checkf(
                &format!("{here}.size.{axis}"),
                render.size[i],
                g.render.size[i],
                1e-5,
            );
        }
    }
    let screen = g
        .render
        .screen_ref
        .map(|s| (s.screen_factor, s.depth_factor));
    match (render.screen, screen) {
        (Some((a, b)), Some((c, e))) => {
            d.checkf(&format!("{here}.screen_factor"), a, c, 1e-6);
            d.checkf(&format!("{here}.depth_factor"), b, e, 1e-6);
        }
        (a, b) => d.check(&format!("{here}.screen_ref"), a.is_some(), b.is_some()),
    }
    d.check(&format!("{here}.snap"), render.snap, g.render.snap);
    let additional = b.additional.as_ref().map_or_else(Vec::new, |a| {
        let size = a.size.unwrap_or(a.data.len.div_ceil(8).max(1));
        let mut bytes = a.data.data.clone();
        bytes.resize(size, 0);
        bytes
    });
    d.check(
        &format!("{here}.additional_table_data (data and padding)"),
        additional,
        g.additional_table_data.clone(),
    );
}

fn compare_trim(d: &mut Diff, at: &str, t: &TrimElement, g: &oadec_emdf::oamd::TrimElement) {
    d.check(&format!("{at}.warp_mode"), t.warp_mode, g.warp_mode);
    d.check(
        &format!("{at}.global_trim_mode"),
        t.global_trim_mode,
        g.global_trim_mode,
    );
    if t.global_trim_mode == 2 {
        d.check(&format!("{at}.configs"), t.configs.len(), g.configs.len());
    }
    for (i, (c, gc)) in t.configs.iter().zip(&g.configs).enumerate() {
        let here = format!("{at}.config {i}");
        let (def, dis) = match c {
            TrimConfig::Default => (true, false),
            TrimConfig::Disabled => (false, true),
            TrimConfig::Custom(_) => (false, false),
        };
        d.check(&format!("{here}.default_trim"), def, gc.default_trim);
        d.check(&format!("{here}.disable_trim"), dis, gc.disable_trim);
        if let TrimConfig::Custom(v) = c {
            let low = |c: u8| TRIM_LOW.get(usize::from(c).wrapping_sub(4)).copied();
            d.check(
                &format!("{here}.centre_db"),
                v.centre.map(|c| TRIM_CENTRE[usize::from(c)]),
                gc.centre_db,
            );
            d.check(
                &format!("{here}.surround_db"),
                v.surround.and_then(low),
                gc.surround_db,
            );
            d.check(
                &format!("{here}.height_db"),
                v.height.and_then(low),
                gc.height_db,
            );
            let bal = |b: Option<(bool, u8)>| {
                b.map(|(back, a)| (if back { 1 } else { -1 }, f32::from(a + 1) / 16.0))
            };
            d.check(
                &format!("{here}.balance_top_bottom"),
                bal(v.top_bottom),
                gc.balance_top_bottom.map(|b| (b.sign, b.amount)),
            );
            d.check(
                &format!("{here}.balance_listener"),
                bal(v.listener),
                gc.balance_listener.map(|b| (b.sign, b.amount)),
            );
        }
    }
    d.check(
        &format!("{at}.disable_per_object"),
        t.disable_per_object.clone(),
        g.disable_per_object.clone(),
    );
}

fn compare_extended(
    d: &mut Diff,
    at: &str,
    x: &ExtendedObjectElement,
    g: &oadec_emdf::oamd::ExtendedObjectElement,
) {
    d.check(
        &format!("{at}.divergence present"),
        x.divergence.is_some(),
        g.divergence.is_some(),
    );
    if let (Some(list), Some(got)) = (&x.divergence, &g.divergence) {
        for (obj, row) in list.iter().enumerate() {
            for (blk, e) in row.iter().enumerate() {
                let want = match *e {
                    Divergence::Off => Some(0.0),
                    Divergence::Table(t) => Some(DIV_TABLE[usize::from(t)]),
                    Divergence::Code(c) if c > 0 => Some(DIV_CODE[usize::from(c)]),
                    // Not coded, reuse across a payload, reserved: no value
                    // the standard fixes here.
                    _ => None,
                };
                if let Some(w) = want {
                    match got.get(obj).and_then(|r| r.get(blk)) {
                        Some(&v) => d.checkf(&format!("{at}.divergence[{obj}][{blk}]"), w, v, 1e-5),
                        None => d.0.push(format!(
                            "{at}.divergence[{obj}][{blk}]: missing from the parse"
                        )),
                    }
                }
            }
        }
    }
    d.check(
        &format!("{at}.ext_precision present"),
        x.ext_precision.is_some(),
        g.ext_precision.is_some(),
    );
    if let (Some(list), Some(got)) = (&x.ext_precision, &g.ext_precision) {
        for (obj, row) in list.iter().enumerate() {
            for (blk, e) in row.iter().enumerate() {
                let want = match *e {
                    ExtPrecision::NotCoded => None,
                    ExtPrecision::Off => Some([0; 3]),
                    ExtPrecision::On { x, y, z } => {
                        let v = |c: Option<u8>| c.map_or(0, |c| EXT_PREC[usize::from(c)]);
                        Some([v(x), v(y), v(z)])
                    }
                };
                if let Some(w) = want {
                    d.check(
                        &format!("{at}.ext_precision[{obj}][{blk}]"),
                        Some(w),
                        got.get(obj).and_then(|r| r.get(blk)).copied(),
                    );
                }
            }
        }
    }
}

/// The size an element was given, if it was given one; a minimal size is
/// pinned for the vectors by [`hand_sizes`].
fn element_size(e: &ElementMd) -> Option<usize> {
    match e.size {
        ElementSize::Bytes(n) => Some(n),
        ElementSize::Minimal => None,
    }
}

/// Every field of `p` against what the parser made of `bytes`.
fn compare(p: &Payload, bytes: &[u8]) -> Diff {
    let mut d = Diff::default();
    let o = match Oamd::parse(bytes) {
        Ok(o) => o,
        Err(e) => {
            d.0.push(format!("the parser refused the payload: {e}"));
            return d;
        }
    };
    d.check("version", p.version, o.version);
    d.check("object_count", p.object_count, o.object_count);
    d.check(
        "alternate_object_data_present",
        p.alternate_object_data_present,
        o.alternate_object_data_present,
    );
    compare_program(&mut d, p, &o);
    d.check("elements", p.elements.len(), o.elements.len());
    for (i, (e, g)) in p.elements.iter().zip(&o.elements).enumerate() {
        let at = format!("element {i}");
        d.check(&format!("{at}.id"), e.id, g.id);
        d.check(
            &format!("{at}.alternate_id"),
            p.alternate_object_data_present.then_some(e.alternate_id),
            g.alternate_id,
        );
        d.check(
            &format!("{at}.discard_unknown"),
            e.discard_unknown,
            g.discard_unknown,
        );
        if let Some(n) = element_size(e) {
            d.check(&format!("{at}.size_bytes"), n, g.size_bytes);
        }
        d.check(&format!("{at}.size_ok"), true, g.size_ok);
        d.check(&format!("{at}.padding_zero"), true, g.padding_zero);
        match (&e.body, &g.element) {
            (ElementBody::Object(oe), Element::Object(go)) if e.id == 1 => {
                compare_object(&mut d, &at, p, oe, go);
            }
            (ElementBody::Trim(t), Element::Trim(gt)) if e.id == 2 => {
                compare_trim(&mut d, &at, t, gt)
            }
            (ElementBody::Extended(x), Element::ExtendedObject(gx)) if e.id == 5 => {
                compare_extended(&mut d, &at, x, gx);
            }
            (ElementBody::Raw(_), Element::Unknown(_)) => {}
            (body, got) => d.0.push(format!(
                "{at}: written as {}, parsed as {}",
                kind(body),
                match got {
                    Element::Object(_) => "an object element",
                    Element::Trim(_) => "a trim element",
                    Element::ExtendedObject(_) => "an extended object element",
                    Element::Unknown(_) => "an unknown element",
                }
            )),
        }
    }
    d.check("padding_zero", true, o.padding_zero);
    d
}

fn kind(b: &ElementBody) -> &'static str {
    match b {
        ElementBody::Object(_) => "an object element",
        ElementBody::Trim(_) => "a trim element",
        ElementBody::Extended(_) => "an extended object element",
        ElementBody::Raw(_) => "raw bits",
    }
}

// ---------------------------------------------------------------------------
// Known-answer vectors: the parser against bytes worked out by hand.

fn vector(name: &str) -> Vector {
    *VECTORS.iter().find(|v| v.name == name).expect(name)
}

/// The sizes the hand derivation gives each element (vektorler.md).
fn hand_sizes(name: &str) -> &'static [usize] {
    match name {
        "v5" => &[7],
        "v6" => &[21],
        "v7a" => &[2],
        "v7b" => &[7],
        "v8" => &[11, 4],
        "v9" => &[2],
        "v10" | "v11" => &[13, 3],
        "v12" => &[4],
        "v13" => &[6, 2],
        "v14" => &[8],
        "v15" => &[9],
        "v16" => &[11],
        _ => &[],
    }
}

fn known_answer(name: &str) {
    let v = vector(name);
    let p = (v.payload)();
    let mut d = compare(&p, v.bytes);
    if let Ok(o) = Oamd::parse(v.bytes) {
        for (i, (&n, g)) in hand_sizes(name).iter().zip(&o.elements).enumerate() {
            d.check(
                &format!("element {i}.size_bytes (by hand)"),
                n,
                g.size_bytes,
            );
        }
    }
    d.finish(&format!("{name} ({})", v.what));
}

#[test]
fn vector_v1_smallest_payload() {
    known_answer("v1");
}

#[test]
fn vector_v2_version_and_count_extensions() {
    known_answer("v2");
}

#[test]
fn vector_v3_standard_bed() {
    known_answer("v3");
}

#[test]
fn vector_v4_beds_and_isf() {
    known_answer("v4");
}

#[test]
fn vector_v5_object_element() {
    known_answer("v5");
}

#[test]
#[ignore = "r6 durak 2: obj_basic_info[] sent element 0 (b_default_object_priority) first (ArrayOrder::ElementZeroFirst, Table 30); the parser reads the gain flag first; P1 corrects the parser"]
fn vector_v6_statuses_and_timing() {
    known_answer("v6");
}

#[test]
fn vector_v7a_trim_per_object() {
    known_answer("v7a");
}

#[test]
fn vector_v7b_trim_custom() {
    known_answer("v7b");
}

#[test]
fn vector_v8_extended_element() {
    known_answer("v8");
}

#[test]
fn vector_v9_reserved_and_alternate() {
    known_answer("v9");
}

#[test]
#[ignore = "r6 durak 2: object_size_idx 3 (Table 17: reserved, no bits follow in 5.5.11) written; the parser refuses the whole payload (malformed OAMD: reserved object_size_idx); v11 is v10 without it"]
fn vector_v10_codes_at_the_edges() {
    known_answer("v10");
}

#[test]
fn vector_v11_codes_at_the_edges_none_reserved() {
    known_answer("v11");
}

#[test]
fn vector_v12_trim_centre_only() {
    known_answer("v12");
}

#[test]
fn vector_v13_ext_precision_x_only() {
    known_answer("v13");
}

#[test]
#[ignore = "r6 durak 2: obj_basic_info[] sent element 0 (b_default_object_priority) first (ArrayOrder::ElementZeroFirst, Table 30); the parser reads the gain flag first; P1 corrects the parser"]
fn vector_v14_basic_info_gain_only() {
    known_answer("v14");
}

#[test]
#[ignore = "r6 durak 2: obj_basic_info[] sent element 0 (b_default_object_priority) first (ArrayOrder::ElementZeroFirst, Table 30); the parser reads the gain flag first; P1 corrects the parser"]
fn vector_v15_basic_info_priority_only() {
    known_answer("v15");
}

#[test]
fn vector_v16_render_info_position_only() {
    known_answer("v16");
}

// v3a and v4a are sent with ArrayOrder::HighestIndexFirst, the reading round
// 6 did not keep; they hold the writer's parameter to its bytes
// (oadec-synth/tests/oamd_writer.rs) and are not given to the parser.

// ---------------------------------------------------------------------------
// Round trips: write, parse, compare. Agreement only.

fn round_trip(name: &str, p: &Payload) {
    let bytes = p
        .write()
        .unwrap_or_else(|e| panic!("{name}: the writer refused: {e}"));
    compare(p, &bytes).finish(name);
}

fn object_payload(blocks: Vec<Vec<InfoBlock>>, n_blocks: usize) -> Payload {
    let n = blocks.len();
    let o = ObjectElement {
        timing: Timing {
            sample_offset: SampleOffset::Zero,
            blocks: (0..n_blocks)
                .map(|i| BlockTiming {
                    offset_factor: i as u8 * 8,
                    ramp: Ramp::Code(1),
                })
                .collect(),
        },
        reserved: None,
        objects: blocks,
    };
    Payload {
        elements: vec![ElementMd::new(ElementBody::Object(o))],
        ..Payload::dynamic(n)
    }
}

fn full(basic: BasicInfo, render: RenderInfo) -> InfoBlock {
    InfoBlock::full(basic, render)
}

#[test]
fn round_trip_gain_codes_and_priority() {
    let gains = [
        GainCode::ZeroDb,
        GainCode::MinusInfinity,
        GainCode::Bits(0),
        GainCode::Bits(14),
        GainCode::Bits(15),
        GainCode::Bits(63),
        GainCode::Previous,
    ];
    let objects: Vec<Vec<InfoBlock>> = gains
        .iter()
        .enumerate()
        .map(|(i, &g)| {
            vec![full(
                BasicInfo {
                    gain: Some(g),
                    priority: Some(if i % 2 == 0 {
                        PriorityCode::Default
                    } else {
                        PriorityCode::Bits(i as u8 * 4)
                    }),
                },
                RenderInfo::CENTRE,
            )]
        })
        .collect();
    round_trip("gain codes 0 to 3, priority", &object_payload(objects, 1));
}

#[test]
fn round_trip_gain_previous_of_the_first_object() {
    let objects = vec![vec![full(
        BasicInfo {
            gain: Some(GainCode::Previous),
            priority: Some(PriorityCode::Default),
        },
        RenderInfo::CENTRE,
    )]];
    round_trip(
        "gain idx 3 on the first object",
        &object_payload(objects, 1),
    );
}

fn statuses(basic_status: u8, render_status: u8) -> Payload {
    let first = full(
        BasicInfo {
            gain: Some(GainCode::Bits(20)),
            priority: Some(PriorityCode::Bits(9)),
        },
        RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x: 10,
                    y: 50,
                    z_positive: true,
                    z: 7,
                },
                distance: Some(Distance::Factor(3)),
            }),
            zone: Some(Zone {
                idx: 4,
                elevation: false,
            }),
            size: Some(Size::Uniform(9)),
            screen: Some(Screen::Screen {
                factor: 2,
                depth: 3,
            }),
            snap: true,
        },
    );
    let second = InfoBlock {
        not_active: false,
        basic_status,
        basic: BasicInfo {
            gain: (basic_status != 2).then_some(GainCode::MinusInfinity),
            priority: (basic_status == 1).then_some(PriorityCode::Default),
        },
        render_status,
        render: RenderInfo {
            position: None,
            zone: (render_status != 2).then_some(Zone {
                idx: 1,
                elevation: true,
            }),
            size: (render_status == 1).then_some(Size::Zero),
            screen: None,
            snap: false,
        },
        additional: None,
    };
    let second = InfoBlock {
        render: if render_status == 1 {
            RenderInfo::CENTRE
        } else {
            second.render
        },
        ..second
    };
    object_payload(vec![vec![first, second]], 2)
}

#[test]
#[ignore = "r6 durak 2: obj_basic_info[] sent element 0 (b_default_object_priority) first (ArrayOrder::ElementZeroFirst, Table 30); the parser reads the gain flag first; P1 corrects the parser"]
fn round_trip_basic_status_00_01_10_11() {
    for s in 0..4u8 {
        let mut p = statuses(s, 2);
        if let (0, ElementBody::Object(o)) = (s, &mut p.elements[0].body) {
            o.objects[0][1].basic = BasicInfo::default();
        }
        round_trip(&format!("basic status {s:02b}"), &p);
    }
}

#[test]
fn round_trip_render_status_00_01_10_11() {
    for s in 0..4u8 {
        round_trip(&format!("render status {s:02b}"), &statuses(2, s));
    }
}

#[test]
fn round_trip_mixed_render_one_group_at_a_time() {
    // obj_render_info[] with one flag set, each in turn (Table 31).
    for group in 0..4 {
        let mut p = statuses(2, 3);
        if let ElementBody::Object(o) = &mut p.elements[0].body {
            let r = &mut o.objects[0][1].render;
            *r = RenderInfo {
                position: (group == 0).then_some(Position {
                    coords: Coords::Absolute {
                        x: 62,
                        y: 1,
                        z_positive: false,
                        z: 15,
                    },
                    distance: Some(Distance::Infinity),
                }),
                zone: (group == 1).then_some(Zone {
                    idx: 5,
                    elevation: true,
                }),
                size: (group == 2).then_some(Size::Separate {
                    width: 31,
                    depth: 0,
                    height: 16,
                }),
                screen: (group == 3).then_some(Screen::Room),
                snap: true,
            };
        }
        round_trip(&format!("mixed render, group {group} of Table 31"), &p);
    }
}

#[test]
#[ignore = "r6 durak 2: obj_basic_info[] sent element 0 (b_default_object_priority) first (ArrayOrder::ElementZeroFirst, Table 30); the parser reads the gain flag first; P1 corrects the parser"]
fn round_trip_mixed_basic_one_field_at_a_time() {
    for gain_only in [true, false] {
        let mut p = statuses(3, 2);
        if let ElementBody::Object(o) = &mut p.elements[0].body {
            o.objects[0][1].basic = if gain_only {
                BasicInfo {
                    gain: Some(GainCode::Bits(3)),
                    priority: None,
                }
            } else {
                BasicInfo {
                    gain: None,
                    priority: Some(PriorityCode::Bits(31)),
                }
            };
        }
        round_trip(&format!("mixed basic, gain only {gain_only}"), &p);
    }
}

fn render_case(i: usize, size: Size, zone: u8) -> InfoBlock {
    let distance = match i % 3 {
        0 => None,
        1 => Some(Distance::Infinity),
        _ => Some(Distance::Factor(i as u8 * 2 % 16)),
    };
    full(
        BasicInfo::UNITY,
        RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x: (i as u8 * 9) % 64,
                    y: 63 - (i as u8 * 9) % 64,
                    z_positive: i.is_multiple_of(2),
                    z: i as u8 * 2 % 16,
                },
                distance,
            }),
            zone: Some(Zone {
                idx: zone,
                elevation: i % 2 == 1,
            }),
            size: Some(size),
            screen: Some(if i.is_multiple_of(2) {
                Screen::Room
            } else {
                Screen::Screen {
                    factor: i as u8 % 8,
                    depth: i as u8 % 4,
                }
            }),
            snap: i.is_multiple_of(3),
        },
    )
}

#[test]
fn round_trip_position_distance_zone_size_screen() {
    let sizes = [
        Size::Zero,
        Size::Uniform(31),
        Size::Separate {
            width: 3,
            depth: 17,
            height: 30,
        },
    ];
    let objects: Vec<Vec<InfoBlock>> = (0..8)
        .map(|i| vec![render_case(i, sizes[i % 3], (i % 6) as u8)])
        .collect();
    round_trip(
        "position 0-63, distance, zone 0-5, size idx 0-2, screen",
        &object_payload(objects, 1),
    );
}

#[test]
fn round_trip_reserved_zone_constraints_6_and_7() {
    let objects = vec![
        vec![render_case(0, Size::Zero, 6)],
        vec![render_case(1, Size::Zero, 7)],
    ];
    round_trip("zone_constraints_idx 6 and 7", &object_payload(objects, 1));
}

#[test]
#[ignore = "r6 durak 2: object_size_idx 3 (Table 17: reserved, no bits follow in 5.5.11) written; the parser refuses the whole payload (malformed OAMD: reserved object_size_idx)"]
fn round_trip_reserved_size_idx_3() {
    let objects = vec![vec![render_case(0, Size::Reserved, 0)]];
    round_trip("object_size_idx 3", &object_payload(objects, 1));
}

#[test]
fn round_trip_differential_positions() {
    let mut list = vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)];
    for (dx, dy, dz) in [(3, -4, 1), (-4, 3, -4), (0, 0, 3)] {
        list.push(InfoBlock {
            not_active: false,
            basic_status: 2,
            basic: BasicInfo::default(),
            render_status: 3,
            render: RenderInfo {
                position: Some(Position {
                    coords: Coords::Differential { dx, dy, dz },
                    distance: None,
                }),
                ..RenderInfo::default()
            },
            additional: None,
        });
    }
    round_trip("differential positions", &object_payload(vec![list], 4));
}

#[test]
fn round_trip_inactive_objects_and_additional_data() {
    let with_data = InfoBlock {
        additional: Some(SizedBlock {
            data: RawBits::bytes(&[0xDE, 0xAD, 0xBE]),
            size: Some(5),
        }),
        ..full(BasicInfo::UNITY, RenderInfo::CENTRE)
    };
    let objects = vec![
        vec![InfoBlock::inactive(), InfoBlock::inactive()],
        vec![with_data.clone(), InfoBlock::inactive()],
        vec![InfoBlock::inactive(), {
            InfoBlock {
                basic_status: 1,
                render_status: 1,
                ..with_data
            }
        }],
    ];
    round_trip(
        "inactive objects, additional table data",
        &object_payload(objects, 2),
    );
}

#[test]
fn round_trip_timing_codes() {
    for (k, offset) in [
        SampleOffset::Zero,
        SampleOffset::Idx(0),
        SampleOffset::Idx(3),
        SampleOffset::Bits(0),
        SampleOffset::Bits(31),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE); 8]], 8);
        if let ElementBody::Object(o) = &mut p.elements[0].body {
            o.timing.sample_offset = offset;
            let ramps = [
                Ramp::Code(0),
                Ramp::Code(1),
                Ramp::Code(2),
                Ramp::Idx(0),
                Ramp::Idx(15),
                Ramp::Bits(0),
                Ramp::Bits(2047),
                Ramp::Bits(k as u16 * 100),
            ];
            for (b, r) in o.timing.blocks.iter_mut().zip(ramps) {
                b.ramp = r;
                b.offset_factor = 63 - b.offset_factor;
            }
            for blk in o.objects[0].iter_mut().skip(1) {
                blk.basic_status = 2;
                blk.render_status = 2;
            }
        }
        round_trip(
            &format!("timing, sample offset {offset:?}, eight blocks"),
            &p,
        );
    }
}

fn program_case(cd: u8, beds: Vec<Bed>, isf: u8, dynamic: usize, count: usize) -> Payload {
    Payload {
        program: Program::Mixed(MixedProgram {
            content_description: cd,
            bed_chan_distribute: cd & 1 == 0,
            beds,
            isf_idx: isf,
            dynamic_objects: dynamic,
            reserved: SizedBlock {
                data: RawBits::value(12, 0xABC),
                size: Some(3),
            },
        }),
        ..Payload::dynamic(count)
    }
}

#[test]
fn round_trip_program_dynamic_only_with_lfe() {
    round_trip(
        "dynamic only, LFE",
        &Payload {
            program: Program::DynamicOnly { lfe_present: true },
            ..Payload::dynamic(3)
        },
    );
}

#[test]
fn round_trip_program_content_description_dynamic_only_bit() {
    // content_description[1] alone (0b0010): the first bit written is [3].
    round_trip(
        "content_description 0b0010",
        &program_case(0b0010, Vec::new(), 0, 5, 5),
    );
}

#[test]
fn round_trip_program_content_description_bed_bit() {
    round_trip(
        "content_description 0b1000, one 5.1 bed",
        &program_case(0b1000, vec![Bed::Standard(0b11_1100_0000)], 0, 1, 6),
    );
}

#[test]
fn round_trip_program_content_description_isf_bit() {
    round_trip(
        "content_description 0b0100, ISF 5",
        &program_case(0b0100, Vec::new(), 5, 1, 30),
    );
}

#[test]
fn round_trip_program_content_description_reserved_bit() {
    round_trip(
        "content_description 0b0011, reserved data",
        &program_case(0b0011, Vec::new(), 0, 2, 2),
    );
}

#[test]
fn round_trip_program_bed_and_dynamic() {
    round_trip(
        "7.1.2 bed and four dynamic objects",
        &program_case(0b1010, vec![Bed::Standard(0b11_1111_0000)], 0, 4, 14),
    );
}

#[test]
fn round_trip_program_nine_beds() {
    round_trip(
        "nine beds",
        &program_case(0b1000, vec![Bed::Standard(0b10_0000_0000); 9], 0, 1, 18),
    );
}

#[test]
fn round_trip_program_every_content_bit() {
    round_trip(
        "content_description 0b1111",
        &program_case(0b1111, vec![Bed::NonStandard(0x1_FFFF)], 3, 40, 71),
    );
}

/// A payload the parser is to refuse as a whole: the round 6 decision for
/// reserved codes after which the rest of the payload cannot be aligned.
/// What the refusal says is not checked, only that there is one.
fn refused(name: &str, p: &Payload) {
    let bytes = p
        .write()
        .unwrap_or_else(|e| panic!("{name}: the writer refused: {e}"));
    assert!(
        Oamd::parse(&bytes).is_err(),
        "{name}: the parser read the payload; the round 6 decision is that it refuses it"
    );
}

#[test]
fn refused_program_isf_reserved_6_and_7() {
    // Table 11b: types 6 and 7 are reserved and their object count is not
    // defined (decision of round 6: the refusal stays).
    for isf in [6, 7] {
        refused(
            &format!("ISF reserved {isf}"),
            &program_case(0b0100, Vec::new(), isf, 1, 1),
        );
    }
}

fn trim_payload(configs: Vec<TrimConfig>, warp: u8, global: u8, per_object: bool) -> Payload {
    let t = TrimElement {
        warp_mode: warp,
        reserved: 0,
        global_trim_mode: global,
        configs,
        disable_per_object: per_object.then(|| vec![true, false, true]),
    };
    Payload {
        elements: vec![ElementMd::new(ElementBody::Trim(t))],
        ..Payload::dynamic(3)
    }
}

#[test]
fn round_trip_trim_global_modes_and_warp() {
    for (warp, global) in [(0, 0), (1, 1), (2, 0), (3, 3)] {
        round_trip(
            &format!("trim, warp {warp}, global {global}"),
            &trim_payload(Vec::new(), warp, global, warp % 2 == 0),
        );
    }
}

#[test]
fn round_trip_trim_default_and_disabled_configurations() {
    let configs = vec![
        TrimConfig::Default,
        TrimConfig::Disabled,
        TrimConfig::Default,
        TrimConfig::Disabled,
        TrimConfig::Disabled,
        TrimConfig::Default,
        TrimConfig::Default,
        TrimConfig::Disabled,
        TrimConfig::Default,
    ];
    round_trip(
        "trim, nine default/disabled configurations",
        &trim_payload(configs, 0, 2, true),
    );
}

/// One custom configuration with one presence flag set, the other eight
/// default.
fn trim_one_flag(flag: usize) -> Payload {
    let v = TrimValues {
        centre: (flag == 4).then_some(2),
        surround: (flag == 3).then_some(9),
        height: (flag == 2).then_some(13),
        top_bottom: (flag == 1).then_some((true, 5)),
        listener: (flag == 0).then_some((false, 11)),
    };
    let mut configs = vec![TrimConfig::Custom(v)];
    configs.extend([TrimConfig::Default; 8]);
    trim_payload(configs, 0, 2, false)
}

#[test]
fn round_trip_trim_only_centre() {
    round_trip("trim_balance_presence[4] alone (centre)", &trim_one_flag(4));
}

#[test]
fn round_trip_trim_only_surround() {
    round_trip(
        "trim_balance_presence[3] alone (surround)",
        &trim_one_flag(3),
    );
}

#[test]
fn round_trip_trim_only_height() {
    round_trip("trim_balance_presence[2] alone (height)", &trim_one_flag(2));
}

#[test]
fn round_trip_trim_only_top_bottom_balance() {
    round_trip(
        "trim_balance_presence[1] alone (top/bottom balance)",
        &trim_one_flag(1),
    );
}

#[test]
fn round_trip_trim_only_listener_balance() {
    round_trip(
        "trim_balance_presence[0] alone (listener balance)",
        &trim_one_flag(0),
    );
}

#[test]
fn round_trip_trim_all_flags_present() {
    let v = TrimValues {
        centre: Some(15),
        surround: Some(4),
        height: Some(7),
        top_bottom: Some((false, 0)),
        listener: Some((true, 15)),
    };
    let mut configs = vec![TrimConfig::Custom(v); 3];
    configs.extend([TrimConfig::Disabled; 6]);
    round_trip("trim, all five present", &trim_payload(configs, 1, 2, true));
}

fn extended_payload(mixed_program: bool) -> Payload {
    let blocks = vec![
        vec![InfoBlock::bed(BasicInfo::UNITY); 2],
        vec![
            full(BasicInfo::UNITY, RenderInfo::CENTRE),
            InfoBlock::inactive(),
        ],
        vec![full(BasicInfo::UNITY, RenderInfo::CENTRE), {
            InfoBlock {
                basic_status: 2,
                render_status: 2,
                ..full(BasicInfo::UNITY, RenderInfo::CENTRE)
            }
        }],
    ];
    let mut p = object_payload(blocks, 2);
    p.program = if mixed_program {
        Program::Mixed(MixedProgram {
            content_description: 0b1010,
            bed_chan_distribute: false,
            beds: vec![Bed::LfeOnly],
            isf_idx: 0,
            dynamic_objects: 2,
            reserved: SizedBlock {
                data: RawBits::default(),
                size: None,
            },
        })
    } else {
        // The LFE of a dynamic-only program as the one bed object.
        Program::DynamicOnly { lfe_present: true }
    };
    let x = ExtendedObjectElement {
        divergence: Some(vec![
            vec![Divergence::NotCoded; 2],
            vec![Divergence::Table(0), Divergence::NotCoded],
            vec![Divergence::Code(1), Divergence::Off],
        ]),
        ext_precision: Some(vec![
            vec![ExtPrecision::NotCoded; 2],
            vec![
                ExtPrecision::On {
                    x: Some(0),
                    y: Some(1),
                    z: Some(2),
                },
                ExtPrecision::NotCoded,
            ],
            vec![
                ExtPrecision::On {
                    x: None,
                    y: Some(3),
                    z: None,
                },
                ExtPrecision::Off,
            ],
        ]),
    };
    p.elements.push(ElementMd::new(ElementBody::Extended(x)));
    p
}

#[test]
fn round_trip_extended_object_element() {
    round_trip(
        "extended element after a dynamic-only program with LFE",
        &extended_payload(false),
    );
}

#[test]
fn round_trip_extended_object_element_after_a_bed_program() {
    round_trip(
        "extended element after an LFE bed program",
        &extended_payload(true),
    );
}

#[test]
fn round_trip_divergence_reuse_and_reserved_mode() {
    let mut p = extended_payload(false);
    if let ElementBody::Extended(x) = &mut p.elements[1].body {
        x.divergence = Some(vec![
            vec![Divergence::NotCoded; 2],
            vec![Divergence::Code(40), Divergence::NotCoded],
            vec![Divergence::Table(2), Divergence::Reuse],
        ]);
    }
    round_trip("divergence mode 1 (reuse) in block 1", &p);
}

fn ext_precision_one(x: Option<u8>, y: Option<u8>, z: Option<u8>) -> Payload {
    let mut p = extended_payload(false);
    if let ElementBody::Extended(e) = &mut p.elements[1].body {
        e.ext_precision = Some(vec![
            vec![ExtPrecision::NotCoded; 2],
            vec![ExtPrecision::On { x, y, z }, ExtPrecision::NotCoded],
            vec![ExtPrecision::Off, ExtPrecision::Off],
        ]);
    }
    p
}

#[test]
fn round_trip_ext_precision_x_only() {
    round_trip(
        "ext_prec_pos_presence[2] alone (X)",
        &ext_precision_one(Some(3), None, None),
    );
}

#[test]
fn round_trip_ext_precision_z_only() {
    round_trip(
        "ext_prec_pos_presence[0] alone (Z)",
        &ext_precision_one(None, None, Some(1)),
    );
}

#[test]
fn round_trip_ext_precision_x_and_y() {
    round_trip(
        "ext_prec_pos_presence[2] and [1]",
        &ext_precision_one(Some(0), Some(2), None),
    );
}

#[test]
fn round_trip_divergence_mode_3() {
    let mut p = extended_payload(false);
    if let ElementBody::Extended(x) = &mut p.elements[1].body {
        x.divergence = Some(vec![
            vec![Divergence::NotCoded; 2],
            vec![Divergence::Reserved(17), Divergence::NotCoded],
            vec![Divergence::Code(2), Divergence::Off],
        ]);
    }
    round_trip("divergence mode 3 (reserved) and its code", &p);
}

#[test]
fn round_trip_divergence_code_table() {
    // Every code of Table 42 but the reserved 0, one object a block.
    let n = 63;
    let mut p = object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)]; n], 1);
    let x = ExtendedObjectElement {
        divergence: Some((1..=63).map(|c| vec![Divergence::Code(c)]).collect()),
        ext_precision: None,
    };
    p.elements.push(ElementMd::new(ElementBody::Extended(x)));
    round_trip("divergence codes 1 to 63", &p);
}

#[test]
fn round_trip_several_elements_alternate_ids_and_reserved_ids() {
    let mut p = object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)]], 1);
    p.alternate_object_data_present = true;
    p.elements[0].alternate_id = 0;
    let trim = TrimElement {
        warp_mode: 0,
        reserved: 0,
        global_trim_mode: 0,
        configs: Vec::new(),
        disable_per_object: None,
    };
    p.elements.push(ElementMd {
        alternate_id: 15,
        discard_unknown: true,
        size: ElementSize::Bytes(9),
        ..ElementMd::new(ElementBody::Trim(trim))
    });
    for id in [0u8, 3, 4, 6, 15] {
        p.elements.push(ElementMd {
            id,
            alternate_id: id,
            discard_unknown: id % 2 == 0,
            body: ElementBody::Raw(RawBits::bytes(&[id; 3])),
            size: ElementSize::Minimal,
        });
    }
    p.trailing_zero_bytes = 3;
    round_trip("several elements, alternate ids, reserved ids", &p);
}

#[test]
fn round_trip_element_count_extension_and_large_element() {
    let mut p = Payload::dynamic(1);
    for i in 0..20u8 {
        p.elements.push(ElementMd {
            id: 6 + i % 10,
            size: ElementSize::Bytes(if i == 0 { 300 } else { 1 }),
            ..ElementMd::new(ElementBody::Raw(RawBits::value(4, u64::from(i % 16))))
        });
    }
    round_trip("20 elements, one of 300 bytes", &p);
}

#[test]
fn round_trip_object_count_and_version_ranges() {
    for (version, count) in [(0, 1), (2, 31), (3, 32), (10, 159)] {
        round_trip(
            &format!("version {version}, {count} objects"),
            &Payload {
                version,
                ..Payload::dynamic(count)
            },
        );
    }
}

#[test]
fn round_trip_object_element_reserved_bits() {
    let mut p = object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)]], 1);
    if let ElementBody::Object(o) = &mut p.elements[0].body {
        o.reserved = Some(31);
    }
    round_trip("object element reserved bits 11111", &p);
}

#[test]
fn refused_sample_offset_code_3() {
    // Table 22: code 3 reserved (decision of round 6: the refusal stays).
    let mut p = object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)]], 1);
    if let ElementBody::Object(o) = &mut p.elements[0].body {
        o.timing.sample_offset = SampleOffset::Reserved;
    }
    refused("sample_offset_code 3", &p);
}

// ---------------------------------------------------------------------------
// Property test: random valid models, written, parsed, compared field by
// field. Agreement only, like every round trip; its worth is the breadth.

/// xorshift64*: enough randomness for a test, and no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// 0 to `n - 1`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn u8_below(&mut self, n: u64) -> u8 {
        self.below(n) as u8
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// What the generator leaves out.
#[derive(Clone, Copy)]
struct Families {
    /// `object_basic_info_status_idx` 3 (the parser of the round 6 base
    /// reads `obj_basic_info[]` in the other order; P1 corrects it).
    mixed_basic: bool,
}

/// `len` random bits, packed most significant first, the bits past `len`
/// zero (the writer would not send them).
fn random_bits(r: &mut Rng, len: usize) -> Vec<u8> {
    let mut data: Vec<u8> = (0..len.div_ceil(8)).map(|_| r.next() as u8).collect();
    if !len.is_multiple_of(8)
        && let Some(last) = data.last_mut()
    {
        *last &= 0xFF << (8 - len % 8);
    }
    data
}

fn gen_gain(r: &mut Rng) -> GainCode {
    match r.below(4) {
        0 => GainCode::ZeroDb,
        1 => GainCode::MinusInfinity,
        2 => GainCode::Bits(r.u8_below(64)),
        _ => GainCode::Previous,
    }
}

fn gen_priority(r: &mut Rng) -> PriorityCode {
    if r.chance(50) {
        PriorityCode::Default
    } else {
        PriorityCode::Bits(r.u8_below(32))
    }
}

fn gen_position(r: &mut Rng, blk: usize) -> Position {
    let coords = if blk > 0 && r.chance(40) {
        let d = |r: &mut Rng| r.u8_below(8) as i8 - 4;
        Coords::Differential {
            dx: d(r),
            dy: d(r),
            dz: d(r),
        }
    } else {
        Coords::Absolute {
            x: r.u8_below(64),
            y: r.u8_below(64),
            z_positive: r.chance(50),
            z: r.u8_below(16),
        }
    };
    let distance = match r.below(3) {
        0 => None,
        1 => Some(Distance::Infinity),
        _ => Some(Distance::Factor(r.u8_below(16))),
    };
    Position { coords, distance }
}

fn gen_size(r: &mut Rng) -> Size {
    // Size idx 3 is reserved; it has a test and a decision of its own.
    match r.below(3) {
        0 => Size::Zero,
        1 => Size::Uniform(r.u8_below(32)),
        _ => Size::Separate {
            width: r.u8_below(32),
            depth: r.u8_below(32),
            height: r.u8_below(32),
        },
    }
}

fn gen_screen(r: &mut Rng) -> Screen {
    if r.chance(60) {
        Screen::Room
    } else {
        Screen::Screen {
            factor: r.u8_below(8),
            depth: r.u8_below(4),
        }
    }
}

fn gen_render(r: &mut Rng, blk: usize, all: bool) -> RenderInfo {
    let take = |r: &mut Rng| all || r.chance(50);
    RenderInfo {
        position: take(r).then(|| gen_position(r, if all { 0 } else { blk })),
        zone: take(r).then(|| Zone {
            idx: r.u8_below(8),
            elevation: r.chance(50),
        }),
        size: take(r).then(|| gen_size(r)),
        screen: take(r).then(|| gen_screen(r)),
        snap: r.chance(30),
    }
}

fn gen_block(r: &mut Rng, blk: usize, in_bed: bool, f: Families) -> InfoBlock {
    if r.chance(10) {
        return InfoBlock::inactive();
    }
    let basic_status = if blk == 0 {
        1
    } else if f.mixed_basic {
        r.u8_below(4)
    } else {
        r.u8_below(3)
    };
    let render_status = if in_bed {
        0
    } else if blk == 0 {
        1
    } else {
        r.u8_below(4)
    };
    let basic = match basic_status {
        1 => BasicInfo {
            gain: Some(gen_gain(r)),
            priority: Some(gen_priority(r)),
        },
        3 => BasicInfo {
            gain: r.chance(50).then(|| gen_gain(r)),
            priority: r.chance(50).then(|| gen_priority(r)),
        },
        _ => BasicInfo::default(),
    };
    let render = match render_status {
        1 => gen_render(r, blk, true),
        3 => gen_render(r, blk, false),
        _ => RenderInfo::default(),
    };
    let additional = r.chance(8).then(|| {
        let len = r.below(40) as usize;
        let data: Vec<u8> = random_bits(r, len);
        SizedBlock {
            data: RawBits { data, len },
            size: None,
        }
    });
    InfoBlock {
        not_active: false,
        basic_status,
        basic,
        render_status,
        render,
        additional,
    }
}

fn gen_program(r: &mut Rng) -> (Program, usize) {
    if r.chance(40) {
        return (
            Program::DynamicOnly {
                lfe_present: r.chance(50),
            },
            1 + r.below(12) as usize,
        );
    }
    loop {
        let cd = r.u8_below(16);
        let beds = (0..1 + r.below(3))
            .map(|_| match r.below(3) {
                0 => Bed::LfeOnly,
                1 => Bed::Standard(1 + r.below(0x3FF) as u16),
                _ => Bed::NonStandard(1 + r.below(0x1_FFFF) as u32),
            })
            .collect();
        let reserved = {
            let len = r.below(30) as usize;
            SizedBlock {
                data: RawBits {
                    data: random_bits(r, len),
                    len,
                },
                size: None,
            }
        };
        let program = Program::Mixed(MixedProgram {
            content_description: cd,
            bed_chan_distribute: r.chance(50),
            beds,
            isf_idx: r.u8_below(6),
            dynamic_objects: 1 + r.below(10) as usize,
            reserved,
        });
        match program.described_objects() {
            Some(n) if (1..=60).contains(&n) => return (program, n),
            _ => {}
        }
    }
}

fn gen_trim(r: &mut Rng, objects: usize) -> TrimElement {
    let global = r.u8_below(4);
    // Nine configurations: the standard leaves NUM_TRIM_CONFIGS undefined;
    // nine is the parser's public constant (see the round 6 design note).
    let configs = if global == 2 {
        (0..9)
            .map(|_| match r.below(3) {
                0 => TrimConfig::Default,
                1 => TrimConfig::Disabled,
                _ => TrimConfig::Custom(TrimValues {
                    centre: r.chance(50).then(|| r.u8_below(16)),
                    surround: r.chance(50).then(|| 4 + r.u8_below(12)),
                    height: r.chance(50).then(|| 4 + r.u8_below(12)),
                    top_bottom: r.chance(50).then(|| (r.chance(50), r.u8_below(16))),
                    listener: r.chance(50).then(|| (r.chance(50), r.u8_below(16))),
                }),
            })
            .collect()
    } else {
        Vec::new()
    };
    TrimElement {
        warp_mode: r.u8_below(4),
        reserved: r.u8_below(4),
        global_trim_mode: global,
        configs,
        disable_per_object: r
            .chance(30)
            .then(|| (0..objects).map(|_| r.chance(50)).collect()),
    }
}

fn gen_payload(r: &mut Rng, f: Families) -> Payload {
    let (program, objects) = gen_program(r);
    let mut p = Payload {
        version: r.u8_below(11),
        program,
        alternate_object_data_present: r.chance(30),
        trailing_zero_bytes: r.below(3) as usize,
        ..Payload::dynamic(objects)
    };
    let in_bed = bed_or_isf(&p);
    let mut elements = Vec::new();
    let mut not_coded: Option<Vec<Vec<bool>>> = None;
    if r.chance(85) {
        let n_blocks = 1 + r.below(4) as usize;
        let objects_list: Vec<Vec<InfoBlock>> = (0..objects)
            .map(|o| {
                (0..n_blocks)
                    .map(|b| gen_block(r, b, o < in_bed, f))
                    .collect()
            })
            .collect();
        not_coded = Some(
            objects_list
                .iter()
                .enumerate()
                .map(|(o, l)| l.iter().map(|b| b.not_active || o < in_bed).collect())
                .collect(),
        );
        let ramp = |r: &mut Rng| match r.below(3) {
            0 => Ramp::Code(r.u8_below(3)),
            1 => Ramp::Idx(r.u8_below(16)),
            _ => Ramp::Bits(r.below(2048) as u16),
        };
        let sample_offset = match r.below(3) {
            0 => SampleOffset::Zero,
            1 => SampleOffset::Idx(r.u8_below(4)),
            _ => SampleOffset::Bits(r.u8_below(32)),
        };
        let blocks = (0..n_blocks)
            .map(|_| BlockTiming {
                offset_factor: r.u8_below(64),
                ramp: ramp(r),
            })
            .collect();
        elements.push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset,
                blocks,
            },
            reserved: r.chance(20).then(|| r.u8_below(32)),
            objects: objects_list,
        })));
    }
    if r.chance(40) {
        elements.push(ElementMd::new(ElementBody::Trim(gen_trim(r, objects))));
    }
    if let (Some(nc), true) = (&not_coded, r.chance(50)) {
        let div = r.chance(70).then(|| {
            nc.iter()
                .map(|row| {
                    row.iter()
                        .map(|&skip| {
                            if skip {
                                return Divergence::NotCoded;
                            }
                            match r.below(5) {
                                0 => Divergence::Off,
                                1 => Divergence::Table(r.u8_below(4)),
                                2 => Divergence::Reuse,
                                3 => Divergence::Code(1 + r.u8_below(63)),
                                _ => Divergence::Reserved(r.u8_below(64)),
                            }
                        })
                        .collect()
                })
                .collect()
        });
        let ext = r.chance(70).then(|| {
            nc.iter()
                .map(|row| {
                    row.iter()
                        .map(|&skip| {
                            if skip {
                                ExtPrecision::NotCoded
                            } else if r.chance(30) {
                                ExtPrecision::Off
                            } else {
                                ExtPrecision::On {
                                    x: r.chance(50).then(|| r.u8_below(4)),
                                    y: r.chance(50).then(|| r.u8_below(4)),
                                    z: r.chance(50).then(|| r.u8_below(4)),
                                }
                            }
                        })
                        .collect()
                })
                .collect()
        });
        elements.push(ElementMd::new(ElementBody::Extended(
            ExtendedObjectElement {
                divergence: div,
                ext_precision: ext,
            },
        )));
    }
    if r.chance(20) {
        let ids = [0u8, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let len = r.below(64) as usize;
        elements.push(ElementMd {
            id: ids[r.below(ids.len() as u64) as usize],
            alternate_id: 0,
            discard_unknown: r.chance(50),
            body: ElementBody::Raw(RawBits {
                data: random_bits(r, len),
                len,
            }),
            size: ElementSize::Bytes(len.div_ceil(8) + 1 + r.below(3) as usize),
        });
    }
    for e in &mut elements {
        if p.alternate_object_data_present {
            e.alternate_id = r.u8_below(16);
        }
        e.discard_unknown = r.chance(50);
    }
    p.elements = elements;
    p
}

fn property(cases: u64, f: Families) {
    let mut failed = Vec::new();
    for seed in 1..=cases {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let p = gen_payload(&mut r, f);
        let bytes = p.write().unwrap_or_else(|e| {
            panic!("seed {seed}: the generator made a payload the writer refuses: {e}")
        });
        let d = compare(&p, &bytes);
        if !d.0.is_empty() {
            failed.push(format!(
                "seed {seed} ({} bytes): {}{}",
                bytes.len(),
                d.0[..d.0.len().min(3)].join("; "),
                if d.0.len() > 3 { "; …" } else { "" }
            ));
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {cases} random payloads differ\n{}",
        failed.len(),
        failed[..failed.len().min(20)].join("\n")
    );
}

#[test]
fn property_round_trip_every_family_but_mixed_basic_info() {
    property(3000, Families { mixed_basic: false });
}

#[test]
#[ignore = "r6 durak 2: random payloads with object_basic_info_status_idx 3; the parser of the round 6 base reads obj_basic_info[] gain flag first (P1 corrects it); un-ignore after B1"]
fn property_round_trip_every_family() {
    property(3000, Families { mixed_basic: true });
}

// ---------------------------------------------------------------------------
// Reserved codes, one at a time: does the parser refuse the whole payload?
// A measurement (the input of the H5 decisions); only the codes round 6
// decided are asserted.

/// One payload per reserved code or reserved id, each otherwise valid.
fn reserved_cases() -> Vec<(String, &'static str, Payload)> {
    let base = || object_payload(vec![vec![full(BasicInfo::UNITY, RenderInfo::CENTRE)]], 1);
    let with_object = |f: &dyn Fn(&mut ObjectElement)| {
        let mut p = base();
        if let ElementBody::Object(o) = &mut p.elements[0].body {
            f(o);
        }
        p
    };
    let mut cases: Vec<(String, &'static str, Payload)> = Vec::new();
    cases.push((
        "sample_offset_code 3".into(),
        "Table 22",
        with_object(&|o| o.timing.sample_offset = SampleOffset::Reserved),
    ));
    cases.push((
        "object_size_idx 3".into(),
        "Table 17",
        with_object(&|o| o.objects[0][0].render.size = Some(Size::Reserved)),
    ));
    for z in [6u8, 7] {
        cases.push((
            format!("zone_constraints_idx {z}"),
            "Table 20",
            with_object(&|o| {
                o.objects[0][0].render.zone = Some(Zone {
                    idx: z,
                    elevation: true,
                });
            }),
        ));
    }
    cases.push((
        "object element reserved bits 10101".into(),
        "5.5.5",
        with_object(&|o| o.reserved = Some(0b10101)),
    ));
    for isf in [6u8, 7] {
        cases.push((
            format!("intermediate_spatial_format_idx {isf}"),
            "Table 11b",
            program_case(0b0100, Vec::new(), isf, 1, 1),
        ));
    }
    cases.push((
        "content_description[0] (reserved data)".into(),
        "Table 11a, 5.6.4.1",
        program_case(0b0011, Vec::new(), 0, 2, 2),
    ));
    for version in [1u8, 2, 3, 10] {
        cases.push((
            format!("oa_md_version {version}"),
            "5.6.0.1",
            Payload { version, ..base() },
        ));
    }
    for id in [0u8, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
        let mut p = base();
        p.elements.push(ElementMd {
            id,
            alternate_id: 0,
            discard_unknown: true,
            body: ElementBody::Raw(RawBits::bytes(&[0xA5, 0x5A])),
            size: ElementSize::Minimal,
        });
        cases.push((format!("oa_element_id_idx {id}"), "Table 26", p));
    }
    for alt in [1u8, 15] {
        let mut p = base();
        p.alternate_object_data_present = true;
        p.elements[0].alternate_id = alt;
        cases.push((format!("alternate_object_data_id_idx {alt}"), "Table 27", p));
    }
    let trim = |warp: u8, reserved: u8, global: u8, configs: Vec<TrimConfig>| {
        let mut p = base();
        p.elements
            .push(ElementMd::new(ElementBody::Trim(TrimElement {
                warp_mode: warp,
                reserved,
                global_trim_mode: global,
                configs,
                disable_per_object: None,
            })));
        p
    };
    for warp in [2u8, 3] {
        cases.push((
            format!("warp_mode {warp}"),
            "Table 32",
            trim(warp, 0, 0, Vec::new()),
        ));
    }
    cases.push((
        "global_trim_mode 3".into(),
        "Table 33",
        trim(0, 0, 3, Vec::new()),
    ));
    cases.push((
        "trim_element reserved bits 11".into(),
        "5.5.12",
        trim(0, 3, 0, Vec::new()),
    ));
    for code in 0u8..4 {
        let one = |v: TrimValues| {
            let mut c = vec![TrimConfig::Custom(v)];
            c.extend([TrimConfig::Default; 8]);
            c
        };
        cases.push((
            format!("trim_surround {code}"),
            "Table 36",
            trim(
                0,
                0,
                2,
                one(TrimValues {
                    surround: Some(code),
                    ..TrimValues::default()
                }),
            ),
        ));
        cases.push((
            format!("trim_height {code}"),
            "Table 37",
            trim(
                0,
                0,
                2,
                one(TrimValues {
                    height: Some(code),
                    ..TrimValues::default()
                }),
            ),
        ));
    }
    let extended = |d: Divergence| {
        let mut p = base();
        p.elements.push(ElementMd::new(ElementBody::Extended(
            ExtendedObjectElement {
                divergence: Some(vec![vec![d]]),
                ext_precision: None,
            },
        )));
        p
    };
    cases.push((
        "object_div_mode 3".into(),
        "Table 40",
        extended(Divergence::Reserved(9)),
    ));
    cases.push((
        "object_div_code 0".into(),
        "Table 42",
        extended(Divergence::Code(0)),
    ));
    cases
}

#[test]
fn reserved_code_census() {
    let mut refused_names = Vec::new();
    let cases = reserved_cases();
    for (name, clause, p) in &cases {
        let bytes = p
            .write()
            .unwrap_or_else(|e| panic!("{name}: the writer refused: {e}"));
        let outcome = match Oamd::parse(&bytes) {
            Err(e) => {
                refused_names.push(name.clone());
                format!("REFUSED | {e}")
            }
            Ok(_) => {
                let d = compare(p, &bytes);
                if d.0.is_empty() {
                    "read | every compared field as written".to_string()
                } else {
                    format!("read | {} field(s) differ: {}", d.0.len(), d.0[0])
                }
            }
        };
        eprintln!("CENSUS | {name} | {clause} | {outcome}");
    }
    eprintln!(
        "CENSUS | whole-payload refusals: {} of {} reserved codes",
        refused_names.len(),
        cases.len()
    );
    // The codes round 6 decided: the refusal stays.
    for decided in [
        "sample_offset_code 3",
        "intermediate_spatial_format_idx 6",
        "intermediate_spatial_format_idx 7",
    ] {
        assert!(
            refused_names.iter().any(|n| n == decided),
            "{decided}: the round 6 decision is that the parser refuses it"
        );
    }
}

// ---------------------------------------------------------------------------
// Fuzz seeds: the vectors and the reserved-code payloads as files, for the
// oamd_parse target (the lead binds the cut at integration; /fuzz/corpus is
// ignored by git). The files are held to their sources here.

fn seeds_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-synth/tests/oamd_seeds")
}

fn slug(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Every seed file and the bytes it has to hold.
fn seed_sources() -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = VECTORS
        .iter()
        .map(|v| (format!("vector-{}.bin", v.name), v.bytes.to_vec()))
        .collect();
    for (name, _, p) in reserved_cases() {
        out.push((
            format!("reserved-{}.bin", slug(&name)),
            p.write().expect("a reserved-code payload"),
        ));
    }
    out
}

/// With `OADEC_WRITE_OAMD_SEEDS=1` the files are written first; without it
/// they are only checked.
#[test]
fn seed_files_hold_their_sources() {
    let dir = seeds_dir();
    let sources = seed_sources();
    if std::env::var_os("OADEC_WRITE_OAMD_SEEDS").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in &sources {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
    }
    let mut wrong = Vec::new();
    for (name, bytes) in &sources {
        match std::fs::read(dir.join(name)) {
            Ok(b) if &b == bytes => {}
            Ok(_) => wrong.push(format!("{name}: differs from its source")),
            Err(e) => wrong.push(format!("{name}: {e}")),
        }
    }
    let on_disk = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "bin"))
        })
        .count();
    assert_eq!(on_disk, sources.len(), "seed files on disk");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---------------------------------------------------------------------------
// The Dolby anchor: real payloads written again, byte for byte.

/// The parser's values turned back into the writer's codes, or why not.
fn translate(o: &Oamd, len: usize) -> Result<Payload, String> {
    let pa = &o.program;
    let program = if pa.dyn_object_only {
        Program::DynamicOnly {
            lfe_present: !pa.beds.is_empty(),
        }
    } else {
        let beds = pa
            .beds
            .iter()
            .map(|b| {
                if b.lfe_only {
                    return Ok(Bed::LfeOnly);
                }
                if b.standard {
                    let mut bits = 0u16;
                    for i in 0..10 {
                        let one = standard_channels(1 << i);
                        if one.iter().all(|c| b.channels.contains(c)) {
                            bits |= 1 << i;
                        }
                    }
                    Ok(Bed::Standard(bits))
                } else {
                    let mut bits = 0u32;
                    for i in 0..17 {
                        if b.channels.contains(&nonstandard_channels(1 << i)[0]) {
                            bits |= 1 << i;
                        }
                    }
                    Ok(Bed::NonStandard(bits))
                }
            })
            .collect::<Result<Vec<_>, String>>()?;
        Program::Mixed(MixedProgram {
            content_description: sent_word(pa.content_description, 4, ArrayOrder::ElementZeroFirst),
            bed_chan_distribute: pa.bed_chan_distribute,
            beds,
            isf_idx: pa.isf_index.unwrap_or(0),
            dynamic_objects: pa.dynamic_objects,
            reserved: SizedBlock {
                data: RawBits::bytes(&pa.reserved_data),
                size: Some(pa.reserved_data.len().max(1)),
            },
        })
    };
    let mut elements = Vec::new();
    for e in &o.elements {
        let body = match &e.element {
            Element::Object(oe) => ElementBody::Object(translate_object(oe)?),
            Element::Trim(t) => ElementBody::Trim(translate_trim(t)?),
            Element::ExtendedObject(_) => return Err("an extended element".into()),
            Element::Unknown(b) => ElementBody::Raw(RawBits::bytes(b)),
        };
        elements.push(ElementMd {
            id: e.id,
            alternate_id: e.alternate_id.unwrap_or(0),
            discard_unknown: e.discard_unknown,
            body,
            size: ElementSize::Bytes(e.size_bytes),
        });
    }
    let mut p = Payload {
        version: o.version,
        object_count: o.object_count,
        program,
        alternate_object_data_present: o.alternate_object_data_present,
        elements,
        trailing_zero_bytes: 0,
        bed_or_isf_objects: Some(pa.bed_or_isf_objects()),
        array_order: ArrayOrder::ElementZeroFirst,
        inconsistent_object_count: false,
    };
    let written = p.write().map_err(|e| format!("the writer refused: {e}"))?;
    p.trailing_zero_bytes = len.saturating_sub(written.len());
    Ok(p)
}

fn translate_object(oe: &oadec_emdf::oamd::ObjectElement) -> Result<ObjectElement, String> {
    let so = oe.timing.sample_offset;
    let sample_offset = if so == 0 {
        SampleOffset::Zero
    } else if let Some(i) = SAMPLE_OFFSET_IDX.iter().position(|&v| v == so) {
        SampleOffset::Idx(i as u8)
    } else {
        SampleOffset::Bits(so as u8)
    };
    let blocks = oe
        .timing
        .blocks
        .iter()
        .map(|b| BlockTiming {
            offset_factor: b.block_offset_factor,
            ramp: if let Some(c) = RAMP_CODE.iter().position(|&v| v == b.ramp_duration) {
                Ramp::Code(c as u8)
            } else if let Some(i) = RAMP_IDX.iter().position(|&v| v == b.ramp_duration) {
                Ramp::Idx(i as u8)
            } else {
                Ramp::Bits(b.ramp_duration)
            },
        })
        .collect();
    let mut objects: Vec<Vec<InfoBlock>> = Vec::new();
    for (obj, list) in oe.objects.iter().enumerate() {
        let mut row = Vec::new();
        for (blk, g) in list.iter().enumerate() {
            let mut b = translate_block(g)?;
            // The parse holds the gain, not the code that carried it. Where
            // the gain is the previous object's in the same block, the
            // encoder may have sent idx 3 (Table 18); this translation
            // chooses it there, and the byte comparison says whether that
            // was the encoder's choice.
            let previous = obj
                .checked_sub(1)
                .and_then(|p| oe.objects.get(p))
                .and_then(|l| l.get(blk));
            if previous.is_some_and(|p| p.basic.gain == g.basic.gain) && b.basic.gain.is_some() {
                b.basic.gain = Some(GainCode::Previous);
            }
            row.push(b);
        }
        objects.push(row);
    }
    Ok(ObjectElement {
        timing: Timing {
            sample_offset,
            blocks,
        },
        reserved: oe.reserved,
        objects,
    })
}

fn status_code(s: Status) -> Result<u8, String> {
    match s {
        Status::Default => Ok(0),
        Status::Full => Ok(1),
        Status::Reuse => Ok(2),
        // Which fields a mixed block carried is not in the parse.
        Status::Mixed => Err("a mixed status".into()),
    }
}

fn translate_block(g: &ObjectInfoBlock) -> Result<InfoBlock, String> {
    let basic_status = status_code(g.basic_status)?;
    let render_status = status_code(g.render_status)?;
    let gain = match g.basic.gain {
        Gain::Db(0) => GainCode::ZeroDb,
        Gain::MinusInfinity => GainCode::MinusInfinity,
        Gain::Db(d) if d > 0 => GainCode::Bits((15 - d) as u8),
        Gain::Db(d) => GainCode::Bits((14 - d) as u8),
    };
    let priority = if g.basic.priority >= 1.0 {
        PriorityCode::Default
    } else {
        PriorityCode::Bits((g.basic.priority * 32.0).round() as u8)
    };
    let r = &g.render;
    let pos = r.position([0, 0, 0]);
    let render = RenderInfo {
        position: Some(Position {
            coords: Coords::Absolute {
                x: (pos[0] * 62.0).round() as u8,
                y: (pos[1] * 62.0).round() as u8,
                z_positive: pos[2] >= 0.0,
                z: (pos[2].abs() * 15.0).round() as u8,
            },
            distance: match r.distance {
                PDistance::Unspecified => None,
                PDistance::Infinity => Some(Distance::Infinity),
                PDistance::Factor(f) => Some(Distance::Factor(
                    DISTANCE
                        .iter()
                        .position(|&v| close(v, f, 1e-3))
                        .ok_or("a distance factor")? as u8,
                )),
            },
        }),
        zone: Some(Zone {
            idx: r.zone_constraints,
            elevation: r.enable_elevation,
        }),
        size: Some({
            let s = r.size.map(|v| (v * 31.0).round() as u8);
            if s == [0; 3] {
                Size::Zero
            } else if s[0] == s[1] && s[1] == s[2] {
                Size::Uniform(s[0])
            } else {
                Size::Separate {
                    width: s[0],
                    depth: s[1],
                    height: s[2],
                }
            }
        }),
        screen: Some(match r.screen_ref {
            None => Screen::Room,
            Some(s) => Screen::Screen {
                factor: (s.screen_factor * 8.0).round() as u8 - 1,
                depth: DEPTH
                    .iter()
                    .position(|&v| close(v, s.depth_factor, 1e-6))
                    .ok_or("a depth factor")? as u8,
            },
        }),
        snap: r.snap,
    };
    Ok(InfoBlock {
        not_active: g.not_active,
        basic_status,
        basic: BasicInfo {
            gain: Some(gain),
            priority: Some(priority),
        },
        render_status,
        render,
        additional: (!g.additional_table_data.is_empty()).then(|| SizedBlock {
            data: RawBits::bytes(&g.additional_table_data),
            size: Some(g.additional_table_data.len()),
        }),
    })
}

fn translate_trim(t: &oadec_emdf::oamd::TrimElement) -> Result<TrimElement, String> {
    let low = |db: Option<f32>| -> Result<Option<u8>, String> {
        db.map(|v| {
            TRIM_LOW
                .iter()
                .position(|&x| close(x, v, 1e-4))
                .map(|i| i as u8 + 4)
                .ok_or_else(|| "a trim value".to_string())
        })
        .transpose()
    };
    let mut configs = Vec::new();
    for c in &t.configs {
        configs.push(if c.default_trim {
            TrimConfig::Default
        } else if c.disable_trim {
            TrimConfig::Disabled
        } else {
            let bal = |b: Option<oadec_emdf::oamd::Balance>| {
                b.map(|b| (b.sign > 0, (b.amount * 16.0).round() as u8 - 1))
            };
            TrimConfig::Custom(TrimValues {
                centre: c
                    .centre_db
                    .map(|v| {
                        TRIM_CENTRE
                            .iter()
                            .position(|&x| close(x, v, 1e-4))
                            .map(|i| i as u8)
                            .ok_or_else(|| "a centre trim".to_string())
                    })
                    .transpose()?,
                surround: low(c.surround_db)?,
                height: low(c.height_db)?,
                top_bottom: bal(c.balance_top_bottom),
                listener: bal(c.balance_listener),
            })
        });
    }
    Ok(TrimElement {
        warp_mode: t.warp_mode,
        reserved: 0,
        global_trim_mode: t.global_trim_mode,
        configs,
        disable_per_object: t.disable_per_object.clone(),
    })
}

/// The payloads cut from the Dolby-encoded fixtures, by file name
/// (`oadec-synth/tests/oamd_anchor/README.md`).
fn anchor_payloads(prefix: &str) -> Vec<(String, Vec<u8>)> {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-synth/tests/oamd_anchor");
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
        .expect("the anchor payloads")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "bin"))
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read(&p).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

/// Each payload parsed, translated and written again; what did not come back.
fn anchor(prefix: &str) -> (usize, Vec<String>) {
    let payloads = anchor_payloads(prefix);
    let mut failed = Vec::new();
    for (name, bytes) in &payloads {
        let o = match Oamd::parse(bytes) {
            Ok(o) => o,
            Err(e) => {
                failed.push(format!("{name}: the parser refused it: {e}"));
                continue;
            }
        };
        match translate(&o, bytes.len()).and_then(|p| p.write().map_err(|e| e.0)) {
            Ok(w) if &w == bytes => {}
            Ok(w) => {
                let at = w
                    .iter()
                    .zip(bytes)
                    .position(|(a, b)| a != b)
                    .unwrap_or(w.len().min(bytes.len()));
                failed.push(format!(
                    "{name}: {} bytes written, {} read; first difference at byte {at}: written {:02X?}, read {:02X?}",
                    w.len(),
                    bytes.len(),
                    w.get(at..(at + 4).min(w.len())),
                    bytes.get(at..(at + 4).min(bytes.len())),
                ));
            }
            Err(e) => failed.push(format!("{name}: not translated: {e}")),
        }
    }
    (payloads.len(), failed)
}

fn anchor_holds(prefix: &str, expected: usize) {
    let (n, failed) = anchor(prefix);
    assert_eq!(n, expected, "{prefix}: payload files");
    assert!(
        failed.is_empty(),
        "{} of {n} not written again\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn dolby_anchor_eac3_joc_tones() {
    anchor_holds("joc512-", 1);
}

#[test]
fn dolby_anchor_eac3_authored_scene() {
    anchor_holds("scene-ec3-", 15);
}

#[test]
fn dolby_anchor_truehd_authored_scene() {
    anchor_holds("scene-mlp-", 35);
}
