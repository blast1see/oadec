//! Round 8, WP4: what `oamd --dump` and `emdf --dump` say of each object.
//!
//! Clause 5.6.4.8 of ETSI TS 103 420 V1.2.1 orders the objects of a payload
//! as the objects of the beds, then the objects of the intermediate spatial
//! format (ISF), then the dynamic objects; `b_object_in_bed_or_ISF` is set
//! for the first two classes alike. The dumps print the class of each
//! object, and the two payloads below have objects of all three classes.
//!
//! The payloads are written bit by bit from the syntax of clause 5.5 (not by
//! `oadec-synth`) and must equal the hex beside them, which an independent
//! rebuild (a standard-library Python script outside the repository, from
//! the same field tables) printed. Each rides in an EMDF container in the
//! first frame group of a carrier stream (`support::carrier`): a test vector
//! for oadec, never one a Dolby decoder is claimed to accept.

mod support;

use oadec_emdf::container::PAYLOAD_ID_OAMD;
use oadec_engine::source::Source;
use oadec_engine::{emdf, oamd};

use support::carrier::{self, FIXTURE_71};

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn push(&mut self, n: usize, value: u64) {
        assert!(value < (1 << n), "{value} in {n} bits");
        for i in (0..n).rev() {
            self.0.push((value >> i) & 1 == 1);
        }
    }

    fn append(&mut self, other: &Self) {
        self.0.extend_from_slice(&other.0);
    }

    fn bytes(&self) -> Vec<u8> {
        self.0
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |b, (i, &bit)| b | (u8::from(bit) << (7 - i)))
            })
            .collect()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `object_info_block(0)` (clause 5.5.9) of an object in a bed or the ISF:
/// active, gain index 0 (0 dB, table 18), the default priority, no render
/// info (clause 5.6.4.8), no table data.
fn bed_or_isf_block(b: &mut Bits) {
    b.push(1, 0); // b_object_not_active
    b.push(2, 0); // object_gain_idx: 0 dB
    b.push(1, 1); // b_default_object_priority
    b.push(1, 0); // b_additional_table_data_exists
}

/// `object_info_block(0)` of a dynamic object: the basic info as above, and
/// x 10, y 31, z +0, no distance, zone 0, elevation on, size index 0, no
/// screen reference, no snap; no table data.
fn dynamic_block(b: &mut Bits) {
    b.push(1, 0); // b_object_not_active
    b.push(2, 0); // object_gain_idx: 0 dB
    b.push(1, 1); // b_default_object_priority
    b.push(6, 10); // pos3D_X_bits
    b.push(6, 31); // pos3D_Y_bits
    b.push(1, 1); // pos3D_Z_sign_bits
    b.push(4, 0); // pos3D_Z_bits
    b.push(1, 0); // b_object_distance_specified
    b.push(3, 0); // zone_constraints_idx
    b.push(1, 1); // b_enable_elevation
    b.push(2, 0); // object_size_idx
    b.push(1, 0); // b_object_use_screen_ref
    b.push(1, 0); // b_object_snap
    b.push(1, 0); // b_additional_table_data_exists
}

/// A payload of `objects` objects with the programme assignment `program`:
/// version 0, no alternates, one object element (one block at sample
/// offset 0, block offset 0, a ramp of 1536) of `beds_and_isf` bed or ISF
/// objects and `dynamic` dynamic objects, zeros to the byte.
fn payload(program: &Bits, beds_and_isf: usize, dynamic: usize) -> Vec<u8> {
    let mut body = Bits::default();
    body.push(2, 0); // sample_offset_code
    body.push(3, 0); // num_obj_info_blocks_bits: one block
    body.push(6, 0); // block_offset_factor_bits
    body.push(2, 2); // ramp_duration_code: 1536
    body.push(1, 1); // b_reserved_data_not_present
    for _ in 0..beds_and_isf {
        bed_or_isf_block(&mut body);
    }
    for _ in 0..dynamic {
        dynamic_block(&mut body);
    }
    let inner = 1 + body.0.len();
    let size = inner.div_ceil(8);
    let mut w = Bits::default();
    w.push(2, 0); // oa_md_version_bits
    w.push(5, (beds_and_isf + dynamic - 1) as u64); // object_count_bits
    w.append(program);
    w.push(1, 0); // b_alternate_object_data_present
    w.push(4, 1); // oa_element_count_bits
    w.push(4, 1); // oa_element_id_idx: object element
    w.push(4, size as u64 - 1); // oa_element_size_bits
    w.push(1, 0); // b_read_more
    w.push(1, 0); // b_discard_unknown_element
    w.append(&body);
    for _ in inner..size * 8 {
        w.push(1, 0); // padding
    }
    w.bytes()
}

/// `content_description[]` (clause 5.6.0.7, table 11a) is sent element 0
/// first: [0] reserved, [1] dynamic objects, [2] ISF, [3] beds; element `k`
/// of the four is bit `3 - k` of the value.
const DYNAMIC: u64 = 0b0100;
const ISF: u64 = 0b0010;
const BEDS: u64 = 0b0001;

/// SR3.1.0.0 alone (`intermediate_spatial_format_idx` 0, table 11b: M1 M2
/// M3 U1): no bed, four ISF objects, no dynamic object.
fn isf_only() -> Vec<u8> {
    let mut p = Bits::default();
    p.push(1, 0); // b_dyn_object_only_program
    p.push(4, ISF); // content_description[]
    p.push(3, 0); // intermediate_spatial_format_idx: SR3.1.0.0
    payload(&p, 4, 0)
}

/// One LFE-only bed, SR3.1.0.0 and one dynamic object: objects 0 (the
/// LFE), 1 to 4 (the ISF) and 5 (dynamic).
fn mixed() -> Vec<u8> {
    let mut p = Bits::default();
    p.push(1, 0); // b_dyn_object_only_program
    p.push(4, BEDS | ISF | DYNAMIC); // content_description[]
    p.push(1, 0); // b_bed_chan_distribute
    p.push(1, 0); // b_multiple_bed_instances_present
    p.push(1, 1); // b_lfe_only
    p.push(3, 0); // intermediate_spatial_format_idx: SR3.1.0.0
    p.push(5, 0); // num_dynamic_objects_bits: one
    payload(&p, 5, 1)
}

// The independent rebuild's bytes (`r8_vectors.py`).
const ISF_ONLY_HEX: &str = "062011400051084200";
const MIXED_HEX: &str = "0a72001180005108421094fc0200";

/// What each object of a payload is (clause 5.6.4.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Bed,
    Isf,
    Dynamic,
}

/// The carrier with `payload` in an EMDF container of its first frame group.
fn stream(payload: &[u8], independent: &str) -> Source {
    assert_eq!(hex(payload), independent, "the independent rebuild");
    let carrier = carrier::fixture(FIXTURE_71);
    let container = carrier::emdf_container(&[(PAYLOAD_ID_OAMD, payload)]);
    let bytes = carrier::with_containers(&carrier, |g| (g == 0).then(|| container.clone()))
        .expect("the carrier takes the container");
    Source::memory("oamd-dump", bytes)
}

/// The lines `oamd --dump 1` prints for the objects of the first payload, by
/// object index (`    obj  k blk 0: …`).
fn oamd_lines(source: &Source) -> Vec<String> {
    let mut out = Vec::new();
    let opts = oamd::Options {
        json: false,
        dump: Some(1),
    };
    oamd::report(source, &opts, &mut out).expect("oamd reads the stream");
    let text = String::from_utf8(out).unwrap();
    text.lines()
        .filter(|l| l.starts_with("    obj "))
        .map(str::to_string)
        .collect()
}

/// The lines `emdf --dump 1` prints for the objects of the first payload,
/// by object index (`    obj k: …`).
fn emdf_lines(source: &Source) -> Vec<String> {
    let mut out = Vec::new();
    let opts = emdf::Options {
        json: false,
        dump: Some(1),
    };
    emdf::report(source, &opts, &mut out).expect("emdf reads the stream");
    let text = String::from_utf8(out).unwrap();
    text.lines()
        .filter(|l| l.starts_with("    obj "))
        .map(str::to_string)
        .collect()
}

/// The class word of a dump line: what follows the object's prefix, before
/// the gain.
fn label(line: &str) -> Option<&'static str> {
    let rest = &line[line.find(": ").expect("an object line") + 2..];
    ["bed ", "isf "]
        .into_iter()
        .find(|word| rest.starts_with(word))
}

/// Each line's label against the classes, in object order.
fn labels(lines: &[String]) -> Vec<Option<&'static str>> {
    lines.iter().map(|l| label(l)).collect()
}

/// The label of a class, as the dumps name it once the ISF has one.
fn expected(classes: &[Class]) -> Vec<Option<&'static str>> {
    classes
        .iter()
        .map(|c| match c {
            Class::Bed => Some("bed "),
            Class::Isf => Some("isf "),
            Class::Dynamic => None,
        })
        .collect()
}

const MIXED_CLASSES: [Class; 6] = [
    Class::Bed,
    Class::Isf,
    Class::Isf,
    Class::Isf,
    Class::Isf,
    Class::Dynamic,
];

/// The two payloads are what they are written to be: the parser finds the
/// programme each assignment describes, and the summary of the whole
/// stream counts the payload once.
#[test]
fn the_payloads_parse_to_their_programmes() {
    use oadec_emdf::oamd::{BedChannel, Oamd};
    for (bytes, independent, beds, isf, dynamic) in [
        (isf_only(), ISF_ONLY_HEX, vec![], 4, 0),
        (mixed(), MIXED_HEX, vec![vec![BedChannel::LFE]], 4, 1),
    ] {
        assert_eq!(hex(&bytes), independent);
        let p = Oamd::parse(&bytes).expect("the payload parses").program;
        let channels: Vec<Vec<BedChannel>> = p.beds.iter().map(|b| b.channels.clone()).collect();
        assert_eq!(channels, beds, "{independent}");
        assert_eq!(p.isf_index, Some(0), "SR3.1.0.0");
        assert_eq!((p.isf_objects(), p.dynamic_objects), (isf, dynamic));
        let report = oamd::report(
            &stream(&bytes, independent),
            &oamd::Options {
                json: false,
                dump: None,
            },
            &mut std::io::sink(),
        )
        .expect("oamd reads the stream");
        let json = report.json().unwrap();
        assert_eq!(json["payloads"], 1, "{json}");
        assert_eq!(json["parse_errors"], 0, "{json}");
    }
}

/// Today's labels of the classes that keep theirs: the object of a bed is
/// "bed", a dynamic object has no word, in both dumps. The ISF objects are
/// the test below.
#[test]
fn the_dumps_label_a_bed_object_and_leave_a_dynamic_object_unlabelled() {
    let source = stream(&mixed(), MIXED_HEX);
    for (dump, lines) in [("oamd", oamd_lines(&source)), ("emdf", emdf_lines(&source))] {
        assert_eq!(lines.len(), MIXED_CLASSES.len(), "{dump}: {lines:#?}");
        let got = labels(&lines);
        let want = expected(&MIXED_CLASSES);
        for k in [0, 5] {
            assert_eq!(got[k], want[k], "{dump}, object {k}: {}", lines[k]);
        }
    }
}

const ISF_ONLY_CLASSES: [Class; 4] = [Class::Isf, Class::Isf, Class::Isf, Class::Isf];

/// KA-11 (D9), `oamd --dump`: an ISF object is an ISF object. The dump
/// used to label every object for which `b_object_in_bed_or_ISF` holds
/// "bed" (`oamd.rs`, the object lines of `dump_payload`), and the ISF
/// objects of both payloads are not in a bed (clause 5.6.4.8: beds, then
/// ISF, then dynamic objects; the programme says how many of each).
#[test]
fn ka11_oamd_dump_labels_an_isf_object_isf() {
    for (bytes, independent, classes) in [
        (isf_only(), ISF_ONLY_HEX, &ISF_ONLY_CLASSES[..]),
        (mixed(), MIXED_HEX, &MIXED_CLASSES[..]),
    ] {
        let lines = oamd_lines(&stream(&bytes, independent));
        assert_eq!(lines.len(), classes.len(), "{lines:#?}");
        assert_eq!(labels(&lines), expected(classes), "{lines:#?}");
    }
}

/// KA-11 (D9), `emdf --dump`: the same in the dump of the EMDF walk, which
/// writes its own object lines (`emdf.rs`).
#[test]
fn ka11_emdf_dump_labels_an_isf_object_isf() {
    for (bytes, independent, classes) in [
        (isf_only(), ISF_ONLY_HEX, &ISF_ONLY_CLASSES[..]),
        (mixed(), MIXED_HEX, &MIXED_CLASSES[..]),
    ] {
        let lines = emdf_lines(&stream(&bytes, independent));
        assert_eq!(lines.len(), classes.len(), "{lines:#?}");
        assert_eq!(labels(&lines), expected(classes), "{lines:#?}");
    }
}
