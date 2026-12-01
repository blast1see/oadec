//! Round 7, P3: known answers for the loss ledger.
//!
//! `ledger_bytes.rs` makes every kind happen and asks only that it is
//! counted (`> 0`). Here each vector is a run of payloads whose expected
//! counts were worked out by hand, payload by payload, before the test was
//! run; the table above each test says what changes in which payload and
//! what that adds. The counts separate the two rules the ledger applies:
//! "once per change" (payload-wide kinds) and "on every event" (kinds of an
//! update), with the distance's "on an event, or when it changes".
//!
//! Every payload is written bit by bit below from the syntax of ETSI TS 103
//! 420 V1.2.1 clause 5.5, not by `oadec-synth`, and its bytes must equal the
//! hex beside it, which an independent rebuild (a standard-library Python
//! script outside the repository, from the same field tables) printed. The
//! bytes are then read by `Oamd::parse` and taken through the timeline, and
//! for KA-5 and KA-6 into a DAMF set and an ADM file, as `oadec decode` does.
//!
//! Every payload has one dynamic object (element id 10) and no bed, one
//! update block at sample offset 0 and block offset 0, gain 0 dB, the
//! default priority, y 31 and z 0; payload `k` (from 0) starts at sample
//! `1536 k`. KA-1 payload 1, decoded by hand
//! (`01 04 54 00 14 4a 7e 01 00`):
//!
//! | bits  | field (clause)                        | value            |
//! |-------|---------------------------------------|------------------|
//! | 0-1   | `oa_md_version_bits` (5.5.2)          | 0                |
//! | 2-6   | `object_count_bits`                   | 0: one object    |
//! | 7     | `b_dyn_object_only_program` (5.5.3)   | 1                |
//! | 8     | `b_lfe_present`                       | 0                |
//! | 9     | `b_alternate_object_data_present`     | 0                |
//! | 10-13 | `oa_element_count_bits`               | 1                |
//! | 14-17 | `oa_element_id_idx` (5.5.4)           | 1: object        |
//! | 18-22 | `oa_element_size_bits`, `b_read_more` | 5, 0: six bytes  |
//! | 23    | `b_discard_unknown_element`           | 0                |
//! | 24-28 | `sample_offset_code`, blocks (5.5.6)  | 0, 0: one block  |
//! | 29-36 | `block_offset_factor_bits`, ramp code | 0, 2: 1536       |
//! | 37    | `b_reserved_data_not_present` (5.5.5) | 1                |
//! | 38    | `b_object_not_active` (5.5.9)         | 0                |
//! | 39-41 | `object_gain_idx`, default priority   | 0, 1             |
//! | 42-58 | x, y, z sign, z (5.5.11)              | 10, 31, +, 0     |
//! | 59    | `b_object_distance_specified`         | 0                |
//! | 60-63 | `zone_constraints_idx`, elevation     | 0, 1             |
//! | 64-68 | size idx, screen ref, snap, table data| 0, 0, 0, 0       |
//! | 69-71 | padding                               | 0                |

mod support;

use oadec_emdf::oamd::Oamd;
use oadec_spatial::{LossKind, LossLedger, Timeline};
use support::{Ledgers, Outputs, kinds, outputs_of_parsed};

// ---------------------------------------------------------------------------
// The bit writer and the payloads.

#[derive(Default)]
struct Bits {
    bits: Vec<bool>,
}

impl Bits {
    fn push(&mut self, n: usize, value: u64) {
        assert!(n == 64 || value < (1 << n), "{value} in {n} bits");
        for i in (0..n).rev() {
            self.bits.push((value >> i) & 1 == 1);
        }
    }

    fn append(&mut self, other: &Self) {
        self.bits.extend_from_slice(&other.bits);
    }

    fn bytes(&self) -> Vec<u8> {
        self.bits
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |b, (i, &bit)| b | (u8::from(bit) << (7 - i)))
            })
            .collect()
    }
}

/// `object_size_idx` and its codes (clause 5.5.11, table 17).
#[derive(Clone, Copy)]
enum Size {
    Zero,
    Axes(u64, u64, u64),
    Reserved,
}

/// The one update of the one dynamic object.
#[derive(Clone, Copy)]
struct Obj {
    x: u64,
    zone: u64,
    size: Size,
    /// `distance_factor_idx` (table 15) when a distance is specified.
    distance: Option<u64>,
    /// `ramp_duration_code` and, for 3, `ramp_duration_idx` (tables 24, 25).
    ramp: (u64, Option<u64>),
}

const RAMP_1536: (u64, Option<u64>) = (2, None);
const RAMP_32: (u64, Option<u64>) = (3, Some(0));
const RAMP_0: (u64, Option<u64>) = (0, None);
/// Table 15: index 3 is 2.0, index 7 is 5.0.
const DISTANCE_2: Option<u64> = Some(3);
const DISTANCE_5: Option<u64> = Some(7);

const OBJ: Obj = Obj {
    x: 10,
    zone: 0,
    size: Size::Zero,
    distance: None,
    ramp: RAMP_1536,
};

/// `trim_element()` (clause 5.5.12) for one object, `warp_mode` 1.
#[derive(Clone, Copy)]
enum Trim {
    /// `global_trim_mode` 2: configuration 0 not default and not disabled,
    /// with `trim_balance_presence[]` and its one code; the other eight
    /// `b_default_trim`.
    Custom { presence: u64, code: u64 },
    /// Another `global_trim_mode`, which carries no configuration.
    Mode(u64),
}

/// `trim_balance_presence[4]` (centre) is bit 0 and `[3]` (surround) bit 1:
/// element `k` of the five is bit `4 - k`.
const CENTRE: u64 = 0b00001;
const SURROUND: u64 = 0b00010;

#[derive(Clone, Copy)]
struct Payload {
    obj: Obj,
    trim: Option<Trim>,
    /// Reserved element ids, one byte each (table 26).
    unknown: &'static [u64],
    /// `object_div_mode` and `object_div_code` of the object's block in an
    /// extended object element (clause 5.5.14).
    divergence: Option<(u64, u64)>,
}

const P: Payload = Payload {
    obj: OBJ,
    trim: None,
    unknown: &[],
    divergence: None,
};

fn object_element(o: &Obj) -> Bits {
    let mut b = Bits::default();
    b.push(2, 0); // sample_offset_code
    b.push(3, 0); // num_obj_info_blocks_bits: one block
    b.push(6, 0); // block_offset_factor_bits
    b.push(2, o.ramp.0); // ramp_duration_code
    if let Some(idx) = o.ramp.1 {
        b.push(1, 1); // b_use_ramp_duration_idx
        b.push(4, idx); // ramp_duration_idx
    }
    b.push(1, 1); // b_reserved_data_not_present
    b.push(1, 0); // b_object_not_active
    b.push(2, 0); // object_gain_idx: 0 dB
    b.push(1, 1); // b_default_object_priority
    b.push(6, o.x); // pos3D_X_bits
    b.push(6, 31); // pos3D_Y_bits
    b.push(1, 1); // pos3D_Z_sign_bits
    b.push(4, 0); // pos3D_Z_bits
    match o.distance {
        None => b.push(1, 0), // b_object_distance_specified
        Some(idx) => {
            b.push(1, 1);
            b.push(1, 0); // b_object_at_infinity
            b.push(4, idx); // distance_factor_idx
        }
    }
    b.push(3, o.zone); // zone_constraints_idx
    b.push(1, 1); // b_enable_elevation
    match o.size {
        Size::Zero => b.push(2, 0),
        Size::Axes(w, d, h) => {
            b.push(2, 2);
            b.push(5, w);
            b.push(5, d);
            b.push(5, h);
        }
        Size::Reserved => b.push(2, 3),
    }
    b.push(1, 0); // b_object_use_screen_ref
    b.push(1, 0); // b_object_snap
    b.push(1, 0); // b_additional_table_data_exists
    b
}

fn trim_element(t: Trim) -> Bits {
    let mut b = Bits::default();
    b.push(2, 1); // warp_mode: warping, what the outputs read as
    b.push(2, 0); // reserved
    match t {
        Trim::Custom { presence, code } => {
            b.push(2, 2); // global_trim_mode
            b.push(1, 0); // b_default_trim
            b.push(1, 0); // b_disable_trim
            b.push(5, presence); // trim_balance_presence[]
            b.push(4, code);
            for _ in 1..9 {
                b.push(1, 1); // b_default_trim
            }
        }
        Trim::Mode(mode) => b.push(2, mode),
    }
    b.push(1, 0); // b_disable_trim_per_obj
    b
}

fn extended_element(mode: u64, code: u64) -> Bits {
    let mut b = Bits::default();
    b.push(1, 1); // b_obj_div_block
    b.push(1, 1); // b_object_divergence
    b.push(2, mode); // object_div_mode
    if mode == 2 || mode == 3 {
        b.push(6, code); // object_div_code
    }
    b.push(1, 0); // b_ext_prec_pos_block
    b
}

fn payload_bytes(p: &Payload) -> Vec<u8> {
    let mut elements = vec![(1u64, object_element(&p.obj))];
    if let Some(t) = p.trim {
        elements.push((2, trim_element(t)));
    }
    if let Some((mode, code)) = p.divergence {
        elements.push((5, extended_element(mode, code)));
    }
    for &id in p.unknown {
        let mut b = Bits::default();
        b.push(7, 0);
        elements.push((id, b));
    }
    let mut w = Bits::default();
    w.push(2, 0); // oa_md_version_bits
    w.push(5, 0); // object_count_bits: one object
    w.push(1, 1); // b_dyn_object_only_program
    w.push(1, 0); // b_lfe_present
    w.push(1, 0); // b_alternate_object_data_present
    w.push(4, elements.len() as u64); // oa_element_count_bits
    for (id, body) in &elements {
        let inner = 1 + body.bits.len();
        let size = inner.div_ceil(8);
        w.push(4, *id); // oa_element_id_idx
        w.push(4, size as u64 - 1); // oa_element_size_bits
        w.push(1, 0); // b_read_more
        w.push(1, 0); // b_discard_unknown_element
        w.append(body);
        for _ in inner..size * 8 {
            w.push(1, 0); // padding
        }
    }
    w.bytes()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The payloads, their bytes checked against the independent rebuild, and
/// parsed.
fn parsed(payloads: &[Payload], independent: &[&str]) -> Vec<Oamd> {
    assert_eq!(payloads.len(), independent.len());
    payloads
        .iter()
        .zip(independent)
        .enumerate()
        .map(|(k, (p, expected))| {
            let bytes = payload_bytes(p);
            assert_eq!(hex(&bytes), *expected, "payload {}", k + 1);
            Oamd::parse(&bytes).unwrap_or_else(|e| panic!("payload {}: {e}", k + 1))
        })
        .collect()
}

/// The payloads through the timeline at 0, 1536, 3072 …
fn timeline(payloads: &[Payload], independent: &[&str]) -> Timeline {
    let mut t = Timeline::new(false);
    for (k, oamd) in parsed(payloads, independent).iter().enumerate() {
        t.push(oamd, k as u64 * 1536, 0, |_| {})
            .unwrap_or_else(|e| panic!("payload {}: {e}", k + 1));
    }
    t
}

/// The payloads at 0, 1536, 3072 … into a DAMF set and an ADM file.
fn written(tag: &str, payloads: &[Payload], independent: &[&str]) -> Ledgers {
    let at: Vec<(Oamd, u64)> = parsed(payloads, independent)
        .into_iter()
        .enumerate()
        .map(|(k, o)| (o, k as u64 * 1536))
        .collect();
    outputs_of_parsed(tag, &at, &Outputs::default())
}

fn examples(l: &LossLedger, kind: LossKind) -> Vec<(u32, u64)> {
    l.examples(kind).to_vec()
}

// ---------------------------------------------------------------------------
// The independent rebuild's bytes (`ka_recount.py`).

const KA1_HEX: [&str; 6] = [
    "01045400144a7e0100",
    "01045800144a7e118800",
    "01045800144a7e118800",
    "0104580014547e138800",
    "0104540014547e0100",
    "0104580014547e138800",
];
const KA2_HEX: [&str; 5] = [
    "01085400144a7e0100462405bfc0",
    "01085400144a7e0100462405bfc0",
    "01085400144a7e01004624063fc0",
    "01045400144a7e0100",
    "01085400144a7e01004624063fc0",
];
const KA3_HEX: [&str; 5] = [
    "01085400144a7e01006000",
    "01085400144a7e01006000",
    "010c5400144a7e01006000600000",
    "01045400144a7e0100",
    "01085400144a7e01006000",
];
const KA4_HEX: [&str; 2] = ["01085400144a7e01c0a278a0", "01085400144a7e01c0a278a0"];
const KA5_HEX: [&str; 4] = [
    "01045400144a7e0100",
    "0104540014547e0100",
    "010458001c22f3f00800",
    "0104540004687e0100",
];
const KA6_HEX: [&str; 3] = [
    "01045400144a7e0100",
    "01045c00144a7e01888600",
    "01045c00144a7e01888800",
];
const KA7_HEX: [&str; 3] = [
    "01045400144a7e0d00",
    "01045400144a7e0d00",
    "01045400144a7e0d00",
];
const KA8_HEX: [&str; 4] = [
    "01085400144a7e0100462408bfc0",
    "01085400144a7e0100462408bfc0",
    "01085400144a7e01004624097fc0",
    "01085400144a7e0100462408bfc0",
];
const KA8B_HEX: [&str; 4] = [
    "01085400144a7e01004026",
    "01085400144a7e01004026",
    "01085400144a7e01004020",
    "01085400144a7e01004026",
];
const KA8C_HEX: [&str; 3] = [
    "01085400144a7e0100a27000",
    "01085400144a7e0100a27000",
    "01085400144a7e0100a27040",
];

// ---------------------------------------------------------------------------
// The vectors.

/// KA-1, `distance-dropped`: on an event, and on an update that is no event
/// when the distance appears or changes (`program.rs`, the distance branch).
///
/// | payload | x  | distance | event | adds | why                          |
/// |---------|----|----------|-------|------|------------------------------|
/// | 1       | 10 | none     | yes   | 0    | first state, no distance     |
/// | 2       | 10 | 2.0      | no    | +1   | appears (none -> 2.0)        |
/// | 3       | 10 | 2.0      | no    | 0    | the same, no event           |
/// | 4       | 20 | 5.0      | yes   | +1   | an event carrying it         |
/// | 5       | 20 | none     | no    | 0    | none to count                |
/// | 6       | 20 | 5.0      | no    | +1   | appears again (none -> 5.0)  |
///
/// Total 3, at payloads 2, 4 and 6. Two events.
#[test]
fn ka1_distance_counts_events_and_changes() {
    let o = |x, distance| Payload {
        obj: Obj { x, distance, ..OBJ },
        ..P
    };
    let t = timeline(
        &[
            o(10, None),
            o(10, DISTANCE_2),
            o(10, DISTANCE_2),
            o(20, DISTANCE_5),
            o(20, None),
            o(20, DISTANCE_5),
        ],
        &KA1_HEX,
    );
    assert_eq!(t.events, 2);
    assert_eq!(kinds(&t.losses), [("distance-dropped", 3)]);
    assert_eq!(
        examples(&t.losses, LossKind::DistanceDropped),
        [(10, 1536), (10, 4608), (10, 7680)]
    );
}

/// KA-2, `trim-config-dropped`: payload-wide, once per change of the
/// configurations of a trim element of `global_trim_mode` 2; a payload
/// without a trim element changes nothing (`Timeline::trim` and its last
/// value stay). A: centre code 6 (-3 dB), B: centre code 8 (-6 dB), table 35.
///
/// | payload | trim | adds | why                                  |
/// |---------|------|------|--------------------------------------|
/// | 1       | A    | +1   | first                                |
/// | 2       | A    | 0    | the same                             |
/// | 3       | B    | +1   | changed                              |
/// | 4       | none | 0    | no trim element: the last stays B    |
/// | 5       | B    | 0    | the same as the last                 |
///
/// Total 2, at payloads 1 and 3.
#[test]
fn ka2_trim_configurations_count_once_per_change() {
    let a = Some(Trim::Custom {
        presence: CENTRE,
        code: 6,
    });
    let b = Some(Trim::Custom {
        presence: CENTRE,
        code: 8,
    });
    let t = timeline(
        &[
            Payload { trim: a, ..P },
            Payload { trim: a, ..P },
            Payload { trim: b, ..P },
            P,
            Payload { trim: b, ..P },
        ],
        &KA2_HEX,
    );
    assert_eq!(kinds(&t.losses), [("trim-config-dropped", 2)]);
    assert_eq!(
        examples(&t.losses, LossKind::TrimConfigDropped),
        [(0, 0), (0, 3072)]
    );
}

/// KA-3, `unknown-element-dropped`: payload-wide, once per change of the set
/// of reserved ids (table 26); a payload with none resets the set.
///
/// | payload | ids    | adds | why                    |
/// |---------|--------|------|------------------------|
/// | 1       | {3}    | +1   | first                  |
/// | 2       | {3}    | 0    | the same               |
/// | 3       | {3, 6} | +1   | changed                |
/// | 4       | {}     | 0    | none; the set is empty |
/// | 5       | {3}    | +1   | changed from empty     |
///
/// Total 3, at payloads 1, 3 and 5.
#[test]
fn ka3_unknown_elements_count_once_per_change() {
    let t = timeline(
        &[
            Payload { unknown: &[3], ..P },
            Payload { unknown: &[3], ..P },
            Payload {
                unknown: &[3, 6],
                ..P
            },
            P,
            Payload { unknown: &[3], ..P },
        ],
        &KA3_HEX,
    );
    assert_eq!(kinds(&t.losses), [("unknown-element-dropped", 3)]);
    assert_eq!(
        examples(&t.losses, LossKind::UnknownElementDropped),
        [(0, 0), (0, 3072), (0, 6144)]
    );
}

/// KA-4, `reserved-data-dropped` from two sources in one payload:
/// `object_size_idx` 3 (table 17) and `object_div_mode` 3 (table 40), with
/// `object_div_code` 5.
///
/// | payload | size 3 | div mode 3 | adds     | why                         |
/// |---------|--------|------------|----------|-----------------------------|
/// | 1       | yes    | yes        | +1 +1    | two sets, each appears      |
/// | 2       | yes    | yes        | 0        | neither set changed         |
///
/// Decided (round 7, K7): 2. The sources are counted apart, each set once
/// per change: the meaning of each field is lost on its own, and one count
/// per payload would hide which field a change came from. The other count
/// considered was 1, one payload carrying reserved data.
#[test]
fn ka4_two_reserved_sources_in_one_payload_count_apart() {
    let both = Payload {
        obj: Obj {
            size: Size::Reserved,
            ..OBJ
        },
        divergence: Some((3, 5)),
        ..P
    };
    let t = timeline(&[both, both], &KA4_HEX);
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 2)]);
    assert_eq!(
        examples(&t.losses, LossKind::ReservedDataDropped),
        [(0, 0), (0, 0)]
    );
}

/// KA-5, ADM `ramp-replaced`: the ADM profile writes 250 samples, and every
/// block but an object's first whose source ramp is another length is
/// counted, with a histogram by source length. DAMF writes the ramp.
///
/// | payload | x  | ramp (table 24/25) | event | block | adds | histogram |
/// |---------|----|--------------------|-------|-------|------|-----------|
/// | 1       | 10 | code 2: 1536       | yes   | first | 0    |           |
/// | 2       | 20 | code 2: 1536       | yes   | 2     | +1   | 1536      |
/// | 3       | 30 | code 3, idx 0: 32  | yes   | 3     | +1   | 32        |
/// | 4       | 40 | code 0: 0          | yes   | 4     | +1   | 0         |
///
/// Payload 4 restates (offset 0, ramp 0), so the ramp is left out of the
/// comparison; its position changed, so it is an event all the same.
/// Total 3; histogram {0: 1, 32: 1, 1536: 1}.
#[test]
fn ka5_adm_ramps_count_every_block_but_the_first() {
    let o = |x, ramp| Payload {
        obj: Obj { x, ramp, ..OBJ },
        ..P
    };
    let l = written(
        "ka5",
        &[
            o(10, RAMP_1536),
            o(20, RAMP_1536),
            o(30, RAMP_32),
            o(40, RAMP_0),
        ],
        &KA5_HEX,
    );
    assert_eq!(l.adm.count(LossKind::RampReplaced), 3);
    assert_eq!(
        l.adm
            .ramp_sources()
            .iter()
            .map(|(&r, &n)| (r, n))
            .collect::<Vec<_>>(),
        [(0, 1), (32, 1), (1536, 1)]
    );
    assert_eq!(
        examples(&l.adm, LossKind::RampReplaced),
        [(10, 1536), (10, 3072), (10, 4608)]
    );
    assert_eq!(l.damf.count(LossKind::RampReplaced), 0);
}

/// KA-6, `size-axes-collapsed`: every event whose width, depth and height
/// differ (`object_size_idx` 2), counted by each writer.
///
/// | payload | size (w, d, h codes) | event | adds |
/// |---------|----------------------|-------|------|
/// | 1       | idx 0                | yes   | 0    |
/// | 2       | 4, 8, 12             | yes   | +1   |
/// | 3       | 4, 8, 16             | yes   | +1   |
///
/// Total 2 in DAMF and 2 in ADM. In ADM payload 3 changes only the height,
/// which the profile cannot write, so its block is dropped; the event is
/// counted all the same.
#[test]
fn ka6_size_axes_count_the_same_in_both_writers() {
    let o = |size| Payload {
        obj: Obj { size, ..OBJ },
        ..P
    };
    let l = written(
        "ka6",
        &[
            o(Size::Zero),
            o(Size::Axes(4, 8, 12)),
            o(Size::Axes(4, 8, 16)),
        ],
        &KA6_HEX,
    );
    for (name, ledger) in [("damf", &l.damf), ("adm", &l.adm)] {
        assert_eq!(ledger.count(LossKind::SizeAxesCollapsed), 2, "{name}");
        assert_eq!(
            examples(ledger, LossKind::SizeAxesCollapsed),
            [(10, 1536), (10, 3072)],
            "{name}"
        );
    }
}

/// KA-7, `reserved-zone-read-as-all`: on an event whose
/// `zone_constraints_idx` is 6 or 7 (table 20).
///
/// | payload | zone | event | adds | why                         |
/// |---------|------|-------|------|-----------------------------|
/// | 1       | 6    | yes   | +1   | first state                 |
/// | 2       | 6    | no    | 0    | nothing changed: no event   |
/// | 3       | 6    | no    | 0    | the same                    |
///
/// Decided (round 7, K8): 1. The ledger tells what the outputs lose, and an
/// update that is no event is written to neither; how often a stream
/// carries the zone is what `ReservedValues::zones` and the reserved-value
/// rule count. The other count considered was 3, every update carrying it.
#[test]
fn ka7_a_reserved_zone_counts_on_events_only() {
    let z = Payload {
        obj: Obj { zone: 6, ..OBJ },
        ..P
    };
    let t = timeline(&[z, z, z], &KA7_HEX);
    assert_eq!(t.events, 1);
    assert_eq!(kinds(&t.losses), [("reserved-zone-read-as-all", 1)]);
    assert_eq!(
        examples(&t.losses, LossKind::ReservedZoneReadAsAll),
        [(10, 0)]
    );
}

/// KA-8, option B (K3): a `trim_surround` code of 0 to 3 (table 36) gives no
/// value, and the configurations carrying one are reserved data,
/// payload-wide, once per change of the (configuration, field, code) set.
/// The configurations themselves are counted as KA-2 counts them.
///
/// | payload | surround code | reserved set | reserved adds | trim adds |
/// |---------|---------------|--------------|---------------|-----------|
/// | 1       | 2 (reserved)  | {(0, s, 2)}  | +1            | +1        |
/// | 2       | 2             | the same     | 0             | 0         |
/// | 3       | 5 (-1.5 dB)   | {}           | 0             | +1        |
/// | 4       | 2             | {(0, s, 2)}  | +1            | +1        |
///
/// Reserved data 2, at payloads 1 and 4; trim configurations 3. Until round
/// 7 the code read as table 35's +1.5 dB and only the configurations were
/// counted.
#[test]
fn ka8_reserved_trim_codes_count_as_reserved_data_once_per_change() {
    let s = |code| Payload {
        trim: Some(Trim::Custom {
            presence: SURROUND,
            code,
        }),
        ..P
    };
    let t = timeline(&[s(2), s(2), s(5), s(2)], &KA8_HEX);
    assert_eq!(t.losses.count(LossKind::TrimConfigDropped), 3);
    assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 2);
    assert_eq!(
        examples(&t.losses, LossKind::ReservedDataDropped),
        [(0, 0), (0, 4608)]
    );
}

/// KA-8b, option B: `global_trim_mode` 3 (table 33), once per change.
///
/// | payload | mode | adds | why        |
/// |---------|------|------|------------|
/// | 1       | 3    | +1   | appears    |
/// | 2       | 3    | 0    | the same   |
/// | 3       | 0    | 0    | gone       |
/// | 4       | 3    | +1   | back       |
///
/// Total 2, at payloads 1 and 4.
#[test]
fn ka8b_a_reserved_global_trim_mode_counts_once_per_change() {
    let m = |mode| Payload {
        trim: Some(Trim::Mode(mode)),
        ..P
    };
    let t = timeline(&[m(3), m(3), m(0), m(3)], &KA8B_HEX);
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 2)]);
    assert_eq!(
        examples(&t.losses, LossKind::ReservedDataDropped),
        [(0, 0), (0, 4608)]
    );
}

/// KA-8c, option B: `object_div_code` 0 with `object_div_mode` 2 (table
/// 42), once per change of the (object, block) set. Code 2 is a divergence
/// of 0.004026 (code 1 is one of 0; PDF page 53) and is counted as one, on
/// the event or when it changes.
///
/// | payload | code | reserved adds | divergence adds | why               |
/// |---------|------|---------------|-----------------|-------------------|
/// | 1       | 0    | +1            | 0               | appears; value 0  |
/// | 2       | 0    | 0             | 0               | the same          |
/// | 3       | 2    | 0             | +1              | a divergence      |
///
/// Reserved data 1, at payload 1; divergence 1, at payload 3.
#[test]
fn ka8c_a_reserved_divergence_code_counts_once_per_change() {
    let d = |code| Payload {
        divergence: Some((2, code)),
        ..P
    };
    let t = timeline(&[d(0), d(0), d(2)], &KA8C_HEX);
    assert_eq!(t.losses.count(LossKind::ReservedDataDropped), 1);
    assert_eq!(examples(&t.losses, LossKind::ReservedDataDropped), [(0, 0)]);
    assert_eq!(
        examples(&t.losses, LossKind::DivergenceDropped),
        [(10, 3072)]
    );
}
