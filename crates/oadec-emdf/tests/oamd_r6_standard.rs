//! Round 6: the five places where the OAMD parser and ETSI TS 103 420 V1.2.1
//! parted ways (H1 to H5), each pinned by a payload written here by hand.
//!
//! Every payload is built field by field from the syntax of clause 5.5, and
//! every expected value is read off the tables of clause 5.6 (table numbers in
//! the comments). Nothing here is taken from what the parser reads today, from
//! another parser, or from a recorded stream: the writer below is this file's
//! own, and it logs each field with its width, its value and its clause, so a
//! failing test prints the payload it was given as a table.
//!
//! The one convention the standard does not print is the order of the bits of
//! a flag array such as `obj_basic_info[]`. This file uses the repository's
//! rule (`docs/oamd.md`): an `n`-bit array is sent element 0 first, so element
//! `k` is bit `n - 1 - k` of the field read as an unsigned integer. The parser
//! applies that rule to `ext_prec_pos_presence[]` and `trim_balance_presence[]`.
//! `obj_render_info[]` instead uses the syntax indices as bit numbers, as
//! established by render measurements (round 14).
//!
//! H1 and H2 follow the standard. Where the standard is silent or reserves a
//! code (H3, H4, H5) each test is named after the option chosen for it: H3 C,
//! H4 D, H5 B (size 3 and an extended element first).

use oadec_emdf::oamd::{Element, Gain, Oamd, ReservedDivergence, Status};

// ---------------------------------------------------------------------------
// The writer
// ---------------------------------------------------------------------------

/// One field as written: name, width, value, the clause or table it rests on.
struct Field {
    depth: usize,
    name: String,
    bits: u32,
    value: u64,
    clause: &'static str,
}

/// A bit writer that keeps a log of what it wrote.
#[derive(Default)]
struct W {
    bytes: Vec<u8>,
    len: usize,
    log: Vec<Field>,
}

impl W {
    fn bits(&mut self, n: u32, value: u64) {
        assert!(
            n == 64 || value < (1u64 << n),
            "{value} does not fit {n} bits"
        );
        for i in (0..n).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> i) & 1 == 1 {
                let at = self.len / 8;
                self.bytes[at] |= 0x80 >> (self.len % 8);
            }
            self.len += 1;
        }
    }

    /// Writes one syntax element and logs it.
    fn f(&mut self, name: &str, bits: u32, value: u64, clause: &'static str) {
        self.bits(bits, value);
        self.log.push(Field {
            depth: 0,
            name: name.to_owned(),
            bits,
            value,
            clause,
        });
    }

    /// Appends another writer's bits and log, one level deeper.
    fn append(&mut self, other: &W) {
        for i in 0..other.len {
            let bit = (other.bytes[i / 8] >> (7 - i % 8)) & 1;
            self.bits(1, u64::from(bit));
        }
        for field in &other.log {
            self.log.push(Field {
                depth: field.depth + 1,
                name: field.name.clone(),
                bits: field.bits,
                value: field.value,
                clause: field.clause,
            });
        }
    }

    /// The payload as a Markdown table: field, bits, value, clause.
    fn table(&self) -> String {
        let mut s = String::from("| field | bits | value | clause |\n|---|---:|---|---|\n");
        for f in &self.log {
            let value = if f.bits > 1 && f.name.ends_with("[]") {
                format!(
                    "{} (0b{:0width$b})",
                    f.value,
                    f.value,
                    width = f.bits as usize
                )
            } else {
                f.value.to_string()
            };
            s.push_str(&format!(
                "| {}{} | {} | {} | {} |\n",
                "  ".repeat(f.depth),
                f.name,
                f.bits,
                value,
                f.clause
            ));
        }
        s.push_str(&format!(
            "\n{} bits, {} bytes\n",
            self.len,
            self.len.div_ceil(8)
        ));
        s
    }

    /// Pads to a whole byte (clause 5.5.2, `padding`) and returns the bytes.
    fn finish(mut self, label: &str) -> Vec<u8> {
        let pad = (8 - self.len % 8) % 8;
        if pad > 0 {
            self.f("padding", pad as u32, 0, "5.5.2, 5.6.4.14");
        }
        eprintln!("--- payload: {label}\n{}", self.table());
        self.bytes
    }
}

// ---------------------------------------------------------------------------
// The pieces of a payload (clause 5.5)
// ---------------------------------------------------------------------------

/// Element ids of table 26.
const OBJECT_ELEMENT: u64 = 1;
const EXTENDED_OBJECT_ELEMENT: u64 = 5;

/// `object_audio_metadata_payload()` up to the first element (clause 5.5.2),
/// with a dynamic-object-only program without an LFE (clause 5.5.3), so every
/// object is a dynamic object.
fn header(w: &mut W, version: u64, objects: u64, elements: u64) {
    dynamic_program_header(w, version, objects, elements, false);
}

fn dynamic_program_header(w: &mut W, version: u64, objects: u64, elements: u64, lfe: bool) {
    w.f("oa_md_version_bits", 2, version, "5.5.2, 5.6.0.1");
    w.f("object_count_bits", 5, objects - 1, "5.5.2, 5.6.0.2");
    w.f("b_dyn_object_only_program", 1, 1, "5.5.3, 5.6.0.5");
    w.f("b_lfe_present", 1, u64::from(lfe), "5.5.3, 5.6.0.6");
    w.f("b_alternate_object_data_present", 1, 0, "5.5.2, 5.6.0.3");
    w.f("oa_element_count_bits", 4, elements, "5.5.2, 5.6.0.4");
}

/// `oa_element_md()` (clause 5.5.4) around a body: the size counts the
/// discard flag, the element and its padding in whole bytes (clause 5.6.4.3).
fn element(w: &mut W, id: u64, body: &W) {
    let size = (1 + body.len).div_ceil(8);
    assert!((1..=256).contains(&size), "at most two size groups");
    w.f("oa_element_id_idx", 4, id, "5.5.4, table 26");
    if size > 16 {
        w.f(
            "oa_element_size_bits.read",
            4,
            (size as u64 - 1) / 16 - 1,
            "5.5.1",
        );
        w.f("oa_element_size_bits.b_read_more", 1, 1, "5.5.1");
    }
    w.f(
        "oa_element_size_bits.read",
        4,
        (size as u64 - 1) % 16,
        "5.5.1, 5.6.4.3",
    );
    w.f("oa_element_size_bits.b_read_more", 1, 0, "5.5.1");
    w.f("b_discard_unknown_element", 1, 0, "5.5.4, 5.6.4.5");
    w.append(body);
    let pad = size * 8 - 1 - body.len;
    if pad > 0 {
        w.f("padding", pad as u32, 0, "5.5.4, 5.6.4.14");
    }
}

/// `md_update_info()` with `blocks` update blocks and no offsets or ramps
/// (clauses 5.5.6, 5.5.7), then `b_reserved_data_not_present` (clause 5.5.5).
fn timing(w: &mut W, blocks: u64) {
    w.f("sample_offset_code", 2, 0b00, "5.5.6, 5.6.2.1");
    w.f("num_obj_info_blocks_bits", 3, blocks - 1, "5.5.6, 5.6.2.4");
    for _ in 0..blocks {
        w.f("block_offset_factor_bits", 6, 0, "5.5.7, 5.6.2.5");
        w.f("ramp_duration_code", 2, 0b00, "5.5.7, 5.6.2.6");
    }
    w.f("b_reserved_data_not_present", 1, 1, "5.5.5");
}

/// The full `object_render_info()` of block 0 (status 0b01, so
/// `obj_render_info[]` is all true and `b_differential_position_specified`
/// is false: clause 5.5.11), with a size of `object_size_idx` 0 or 1.
fn render_full_block_0(w: &mut W, x: u64, size_bits: Option<u64>) {
    w.f("pos3D_X_bits", 6, x, "5.5.11, 5.6.1.1.8");
    w.f("pos3D_Y_bits", 6, 31, "5.5.11, 5.6.1.1.9");
    w.f("pos3D_Z_sign_bits", 1, 1, "5.5.11, 5.6.1.1.10");
    w.f("pos3D_Z_bits", 4, 0, "5.5.11, 5.6.1.1.11");
    w.f("b_object_distance_specified", 1, 0, "5.5.11, 5.6.1.1.15");
    w.f("zone_constraints_idx", 3, 0, "5.5.11, table 20");
    w.f("b_enable_elevation", 1, 1, "5.5.11, 5.6.1.6.2");
    match size_bits {
        None => w.f("object_size_idx", 2, 0, "5.5.11, table 17"),
        Some(bits) => {
            w.f("object_size_idx", 2, 1, "5.5.11, table 17");
            w.f("object_size_bits", 5, bits, "5.5.11, 5.6.1.2.2");
        }
    }
    w.f("b_object_use_screen_ref", 1, 0, "5.5.11, 5.6.1.1.18");
    w.f("b_object_snap", 1, 0, "5.5.11, 5.6.1.5.1");
}

/// Block 0 of an active dynamic object with a full update: gain 0 dB
/// (`object_gain_idx` 0, table 18), default priority (1.0, clause 5.6.1.3.1),
/// the render info above, no additional table data.
fn plain_block_0(w: &mut W, x: u64) {
    w.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    w.f("object_gain_idx", 2, 0, "5.5.10, table 18");
    w.f("b_default_object_priority", 1, 1, "5.5.10, 5.6.1.3.1");
    render_full_block_0(w, x, None);
    w.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");
}

/// Block 0 of an object that is not active: no basic and no render info
/// (status 0b00, clause 5.5.9), no additional table data.
fn inactive_block_0(w: &mut W) {
    w.f("b_object_not_active", 1, 1, "5.5.9, 5.6.4.6");
    w.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");
}

/// A one-object, one-block object element (clause 5.5.5).
fn one_object_element() -> W {
    let mut o = W::default();
    timing(&mut o, 1);
    plain_block_0(&mut o, 31);
    o
}

/// An extended object element with no divergence and one extended-precision
/// block that carries all three coordinates at code 1 (clauses 5.5.13, 5.5.15).
/// Code 1 is +2 in each of tables 44, 45 and 46; with all three present the
/// expected steps do not depend on which presence bit names which axis.
fn ext_precision_element_for_one_active_object() -> W {
    let mut x = W::default();
    x.f("b_obj_div_block", 1, 0, "5.5.13, 5.6.6.1");
    x.f("b_ext_prec_pos_block", 1, 1, "5.5.13, 5.6.6.2");
    x.f("b_ext_prec_pos", 1, 1, "5.5.15, 5.6.6.4.1");
    x.f("ext_prec_pos_presence[]", 3, 0b111, "5.5.15, table 43");
    x.f("ext_prec_pos3D_X", 2, 1, "5.5.15, table 44");
    x.f("ext_prec_pos3D_Y", 2, 1, "5.5.15, table 45");
    x.f("ext_prec_pos3D_Z", 2, 1, "5.5.15, table 46");
    x
}

/// Every element of the payload fitted its size with zero padding, and so did
/// the payload: the field widths the parser used add up to the ones written.
fn assert_tight(oamd: &Oamd) {
    for (i, e) in oamd.elements.iter().enumerate() {
        assert!(e.size_ok, "element {i} (id {}) overran its size", e.id);
        assert!(
            e.padding_zero && e.padding_bits < 8,
            "element {i} (id {}) ended {} bits early or on non-zero fill",
            e.id,
            e.padding_bits
        );
    }
    assert!(oamd.padding_zero && oamd.padding_bits < 8);
}

fn parse(bytes: &[u8]) -> Oamd {
    match Oamd::parse(bytes) {
        Ok(o) => o,
        Err(e) => panic!("the payload does not parse: {e}"),
    }
}

/// Render group bodies in syntax order. `updated` selects a second set of
/// distinct values, so a full block can spell out the expected mixed result.
fn render_groups(w: &mut W, present: u64, updated: u64, x: u64, later_block: bool) {
    if present & 1 != 0 {
        if later_block {
            w.f("b_differential_position_specified", 1, 0, "5.5.11");
        }
        let moved = updated & 1 != 0;
        w.f("pos3D_X_bits", 6, if moved { 55 } else { x }, "5.5.11");
        w.f("pos3D_Y_bits", 6, if moved { 9 } else { 40 }, "5.5.11");
        w.f("pos3D_Z_sign_bits", 1, u64::from(moved), "5.5.11");
        w.f("pos3D_Z_bits", 4, if moved { 14 } else { 3 }, "5.5.11");
        w.f("b_object_distance_specified", 1, u64::from(moved), "5.5.11");
        if moved {
            w.f("b_object_at_infinity", 1, 1, "5.5.11");
        }
    }
    if present & 2 != 0 {
        let changed = updated & 2 != 0;
        w.f(
            "zone_constraints_idx",
            3,
            if changed { 3 } else { 0 },
            "5.5.11",
        );
        w.f("b_enable_elevation", 1, u64::from(!changed), "5.5.11");
    }
    if present & 4 != 0 {
        let changed = updated & 4 != 0;
        w.f("object_size_idx", 2, u64::from(changed), "5.5.11");
        if changed {
            w.f("object_size_bits", 5, 23, "5.5.11");
        }
    }
    if present & 8 != 0 {
        let enabled = updated & 8 == 0;
        w.f("b_object_use_screen_ref", 1, u64::from(enabled), "5.5.11");
        if enabled {
            w.f("screen_factor_idx", 3, 5, "5.5.11");
            w.f("depth_factor_idx", 2, 2, "5.5.11");
        }
    }
}

fn render_pair(w: &mut W, x: u64, mask: u64, snap: u64, mixed: bool) {
    w.f("b_object_not_active", 1, 0, "5.5.9");
    w.f("object_gain_idx", 2, 0, "5.5.10");
    w.f("b_default_object_priority", 1, 1, "5.5.10");
    render_groups(w, 15, 0, x, false);
    w.f("b_object_snap", 1, 0, "5.5.11");
    w.f("b_additional_table_data_exists", 1, 0, "5.5.9");

    w.f("b_object_not_active", 1, 0, "5.5.9");
    w.f("object_basic_info_status_idx", 2, 2, "5.5.9");
    w.f(
        "object_render_info_status_idx",
        2,
        if mixed { 3 } else { 1 },
        "5.5.9",
    );
    if mixed {
        w.f("obj_render_info[]", 4, mask, "5.5.11, measured bit order");
    }
    render_groups(w, if mixed { mask } else { 15 }, mask, x, true);
    w.f("b_object_snap", 1, snap, "5.5.11");
    w.f("b_additional_table_data_exists", 1, 0, "5.5.9");
}

fn render_mask_payload(mask: u64, snap: u64, mixed: bool) -> Vec<u8> {
    let mut body = W::default();
    timing(&mut body, 2);
    render_pair(&mut body, 10, mask, snap, mixed);
    render_pair(&mut body, 27, 6, 1, false);

    let mut w = W::default();
    header(&mut w, 0, 2, 1);
    element(&mut w, OBJECT_ELEMENT, &body);
    w.finish(&format!(
        "render mask {mask:04b}, snap {snap}, mixed {mixed}"
    ))
}

#[test]
fn mixed_render_matches_full_for_every_nonempty_mask_and_snap() {
    for mask in 1..=15 {
        for snap in 0..=1 {
            let full = parse(&render_mask_payload(mask, snap, false));
            let mixed = parse(&render_mask_payload(mask, snap, true));
            assert_tight(&full);
            assert_tight(&mixed);
            let mut expected = full.object_element().unwrap().clone();
            assert_eq!(expected.objects[0][1].render_status, Status::Full);
            assert_eq!(expected.objects[0][1].render.snap, snap != 0);
            assert_eq!(expected.objects[1][1].render.position_code, [27, 40, -3]);
            expected.objects[0][1].render_status = Status::Mixed;
            assert_eq!(
                mixed.object_element().unwrap(),
                &expected,
                "mask {mask:04b}, snap {snap}"
            );
        }
    }
}

#[test]
fn screen_only_mixed_update_fills_two_blocks_of_lfe_and_fifteen_objects() {
    let mut body = W::default();
    timing(&mut body, 2);
    body.f("b_object_not_active", 1, 0, "5.5.9");
    body.f("object_gain_idx", 2, 0, "5.5.10");
    body.f("b_default_object_priority", 1, 1, "5.5.10");
    body.f("b_additional_table_data_exists", 1, 0, "5.5.9");
    body.f("b_object_not_active", 1, 0, "5.5.9");
    body.f("object_basic_info_status_idx", 2, 2, "5.5.9");
    body.f("b_additional_table_data_exists", 1, 0, "5.5.9");
    for x in 1..=15 {
        render_pair(&mut body, x, 8, x % 2, true);
    }

    let mut w = W::default();
    dynamic_program_header(&mut w, 0, 16, 1, true);
    element(&mut w, OBJECT_ELEMENT, &body);
    let parsed = parse(&w.finish("LFE and fifteen objects with screen-only mixed updates"));
    assert_tight(&parsed);
    assert_eq!(parsed.elements[0].size_bytes, 94);
    assert_eq!(parsed.elements[0].padding_bits, 0);
    let objects = &parsed.object_element().unwrap().objects;
    assert_eq!(objects.len(), 16);
    assert_eq!(objects[0].len(), 2);
    assert!(
        objects[0]
            .iter()
            .all(|b| b.in_bed_or_isf && b.render_status == Status::Default)
    );
    for (index, blocks) in objects.iter().enumerate().skip(1) {
        assert_eq!(blocks.len(), 2);
        assert!(!blocks[0].in_bed_or_isf);
        let mut expected = blocks[0].render;
        assert_eq!(expected.position_code, [index as i8, 40, -3]);
        assert!(expected.screen_ref.is_some());
        expected.screen_ref = None;
        expected.snap = index % 2 != 0;
        assert_eq!(blocks[1].render_status, Status::Mixed);
        assert_eq!(blocks[1].render, expected);
    }
}

// ---------------------------------------------------------------------------
// H1: obj_basic_info[] (clause 5.5.10, table 30)
// ---------------------------------------------------------------------------

/// One dynamic object, two blocks. Block 0 is a full update at -6 dB
/// (`object_gain_idx` 2, `object_gain_bits` 20: table 19 gives 14 - 20) with
/// the default priority 1.0. Block 1 is a mixed update (table 28, status 3)
/// whose `obj_basic_info[]` is `basic_info`, followed by `basic_fields`; its
/// render info is reused (table 29, status 2).
fn h1_payload(
    label: &str,
    basic_info: u64,
    basic_fields: &[(&str, u32, u64, &'static str)],
) -> Vec<u8> {
    let mut o = W::default();
    timing(&mut o, 2);
    // block 0
    o.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    o.f("object_gain_idx", 2, 0b10, "5.5.10, table 18");
    o.f("object_gain_bits", 6, 20, "5.5.10, table 19");
    o.f("b_default_object_priority", 1, 1, "5.5.10, 5.6.1.3.1");
    render_full_block_0(&mut o, 31, None);
    o.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");
    // block 1
    o.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    o.f("object_basic_info_status_idx", 2, 0b11, "5.5.9, table 28");
    o.f("obj_basic_info[]", 2, basic_info, "5.5.10, table 30");
    for &(name, bits, value, clause) in basic_fields {
        o.f(name, bits, value, clause);
    }
    o.f("object_render_info_status_idx", 2, 0b10, "5.5.9, table 29");
    o.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");

    let mut w = W::default();
    header(&mut w, 0, 1, 1);
    element(&mut w, OBJECT_ELEMENT, &o);
    w.finish(label)
}

/// Mixed update of the gain alone. Table 30: element 1 of `obj_basic_info[]`
/// is `object_gain_idx`, element 0 is `b_default_object_priority`. Sent
/// element 0 first, "gain only" is `[0] = 0, [1] = 1`, the field `0b01`.
/// `object_gain_idx` 2 and `object_gain_bits` 3 give 15 - 3 = 12 dB (tables
/// 18, 19). The priority is not sent and keeps block 0's 1.0 (table 28,
/// status 3: the rest equals the previous update).
#[test]
fn h1_a_mixed_update_of_the_gain_alone_reads_the_gain() {
    let bytes = h1_payload(
        "H1, mixed update, gain only",
        0b01,
        &[
            ("object_gain_idx", 2, 0b10, "5.5.10, table 18"),
            ("object_gain_bits", 6, 3, "5.5.10, table 19"),
        ],
    );
    let oamd = parse(&bytes);
    let blocks = &oamd.object_element().expect("an object element").objects[0];
    assert_eq!(blocks[0].basic.gain, Gain::Db(-6), "block 0, table 19");
    assert_eq!(blocks[0].basic.priority, 1.0, "block 0, 5.6.1.3.1");
    assert_eq!(blocks[1].basic_status, Status::Mixed);
    assert_eq!(
        blocks[1].basic.gain,
        Gain::Db(12),
        "block 1: tables 18, 19, 30"
    );
    assert_eq!(
        blocks[1].basic.priority, 1.0,
        "block 1: priority reused (table 28)"
    );
    assert_eq!(blocks[1].render_status, Status::Reuse, "table 29, status 2");
    assert_eq!(blocks[1].render, blocks[0].render);
    assert_tight(&oamd);
}

/// Mixed update of the priority alone: `[0] = 1, [1] = 0`, the field `0b10`;
/// `b_default_object_priority` 0 and `object_priority_bits` 8 give
/// 8 / 32 = 0.25 (clause 5.6.1.3.2). The gain is not sent and keeps block 0's
/// -6 dB.
#[test]
fn h1_a_mixed_update_of_the_priority_alone_reads_the_priority() {
    let bytes = h1_payload(
        "H1, mixed update, priority only",
        0b10,
        &[
            ("b_default_object_priority", 1, 0, "5.5.10, 5.6.1.3.1"),
            ("object_priority_bits", 5, 8, "5.5.10, 5.6.1.3.2"),
        ],
    );
    let oamd = parse(&bytes);
    let blocks = &oamd.object_element().expect("an object element").objects[0];
    assert_eq!(blocks[1].basic_status, Status::Mixed);
    assert_eq!(
        blocks[1].basic.gain,
        Gain::Db(-6),
        "block 1: gain reused (table 28)"
    );
    assert_eq!(
        blocks[1].basic.priority, 0.25,
        "block 1: 5.6.1.3.2, table 30"
    );
    assert_eq!(blocks[1].render_status, Status::Reuse);
    assert_tight(&oamd);
}

// ---------------------------------------------------------------------------
// H2: object_div_mode 3 (clause 5.5.14, table 40)
// ---------------------------------------------------------------------------

/// One dynamic object, one block, then an extended object element whose only
/// divergence block has `object_div_mode` = `mode` and `object_div_code` 26.
/// Clause 5.5.14 reads the six bits of `object_div_code` for mode 2 **and**
/// mode 3; table 40 calls mode 3 "Reserved"; table 42 gives code 26 the value
/// 0,500755 for mode 2.
fn h2_payload(label: &str, mode: u64) -> Vec<u8> {
    let mut x = W::default();
    x.f("b_obj_div_block", 1, 1, "5.5.13, 5.6.6.1");
    x.f("b_object_divergence", 1, 1, "5.5.14, 5.6.6.3.1");
    x.f("object_div_mode", 2, mode, "5.5.14, table 40");
    x.f("object_div_code", 6, 26, "5.5.14, table 42");
    x.f("b_ext_prec_pos_block", 1, 0, "5.5.13, 5.6.6.2");

    let mut w = W::default();
    header(&mut w, 0, 1, 2);
    element(&mut w, OBJECT_ELEMENT, &one_object_element());
    element(&mut w, EXTENDED_OBJECT_ELEMENT, &x);
    w.finish(label)
}

fn divergence_of_object_0(oamd: &Oamd) -> f32 {
    oamd.extended_object_element()
        .expect("an extended object element")
        .divergence
        .as_ref()
        .expect("a divergence block")[0][0]
}

/// The control: mode 2 with code 26 is table 42's 0,500755.
#[test]
fn h2_mode_2_reads_table_42() {
    let oamd = parse(&h2_payload("H2 control, object_div_mode 2", 2));
    assert_eq!(divergence_of_object_0(&oamd), 0.500_755);
    assert_tight(&oamd);
}

/// Mode 3 takes the six bits of `object_div_code` (clause 5.5.14), so the
/// element still ends where its size says. This holds today and must keep
/// holding.
#[test]
fn h2_mode_3_still_takes_the_six_bits_of_its_code() {
    let oamd = parse(&h2_payload("H2, object_div_mode 3, alignment", 3));
    assert_tight(&oamd);
}

/// Mode 3 is reserved (table 40): no table gives it a value, so it may not
/// take table 42's. What it reads as instead is the decision of the round's
/// plan (section 5, P1, stop 2: "6 bits are read, the value is not applied,
/// it is marked"): 0, the value clause 5.5.14 gives a block whose divergence
/// is not coded, and the block is marked in `reserved_divergence`.
#[test]
fn h2_mode_3_does_not_take_the_meaning_of_table_42() {
    let oamd = parse(&h2_payload("H2, object_div_mode 3, value", 3));
    let value = divergence_of_object_0(&oamd);
    assert_ne!(value, 0.500_755, "table 40: mode 3 is reserved, not mode 2");
    assert_eq!(value, 0.0, "plan section 5 P1: value not applied");
    let x = oamd
        .extended_object_element()
        .expect("an extended object element");
    assert_eq!(
        x.reserved_divergence,
        [ReservedDivergence {
            object: 0,
            block: 0,
            code: 26
        }],
        "marked, with its code"
    );
    assert_tight(&oamd);
    // mode 2 carries no mark
    let control = parse(&h2_payload("H2 control, object_div_mode 2", 2));
    assert!(
        control
            .extended_object_element()
            .expect("an extended object element")
            .reserved_divergence
            .is_empty()
    );
}

// ---------------------------------------------------------------------------
// H3: two object elements and an extended object element (standard silent)
// ---------------------------------------------------------------------------

/// Two dynamic objects, one block, three elements: object element A (object 0
/// not active, object 1 active), object element B (object 0 active, object 1
/// not active), then an extended object element. Exactly one object is active
/// in each object element, so the extended element has the same bits whichever
/// it is read against: one `b_ext_prec_pos` and its fields, +2 on every axis.
fn h3_payload() -> Vec<u8> {
    let mut a = W::default();
    timing(&mut a, 1);
    inactive_block_0(&mut a); // object 0
    plain_block_0(&mut a, 10); // object 1
    let mut b = W::default();
    timing(&mut b, 1);
    plain_block_0(&mut b, 50); // object 0
    inactive_block_0(&mut b); // object 1

    let mut w = W::default();
    header(&mut w, 0, 2, 3);
    element(&mut w, OBJECT_ELEMENT, &a);
    element(&mut w, OBJECT_ELEMENT, &b);
    element(
        &mut w,
        EXTENDED_OBJECT_ELEMENT,
        &ext_precision_element_for_one_active_object(),
    );
    w.finish("H3, [object A, object B, extended]")
}

fn steps(oamd: &Oamd, object: usize) -> [i8; 3] {
    oamd.extended_object_element()
        .expect("an extended object element")
        .ext_precision
        .as_ref()
        .expect("an extended precision block")[object][0]
}

/// Option C: an extended element read after an object element other than the
/// first one belongs to an alternate set; it is kept as bytes (as an element
/// of unknown id is) and is not handed out.
#[test]
fn h3_option_c_an_extended_element_after_another_object_element_is_kept_unread() {
    let oamd = parse(&h3_payload());
    assert!(matches!(oamd.elements[2].element, Element::Unknown(_)));
    assert!(oamd.extended_object_element().is_none());
    assert!(oamd.object_element().expect("an object element").objects[0][0].not_active);
}

/// The order that was consistent before stays so: an extended element right
/// after the first object element is read against it, and the one after the
/// second object element is kept unread. Objects A and B as above; the
/// extended elements are the same bits.
#[test]
fn h3_option_c_the_extended_element_of_the_first_object_element_is_read() {
    let mut a = W::default();
    timing(&mut a, 1);
    inactive_block_0(&mut a); // object 0
    plain_block_0(&mut a, 10); // object 1
    let mut b = W::default();
    timing(&mut b, 1);
    plain_block_0(&mut b, 50); // object 0
    inactive_block_0(&mut b); // object 1
    let ext = ext_precision_element_for_one_active_object();

    let mut w = W::default();
    header(&mut w, 0, 2, 4);
    element(&mut w, OBJECT_ELEMENT, &a);
    element(&mut w, EXTENDED_OBJECT_ELEMENT, &ext);
    element(&mut w, OBJECT_ELEMENT, &b);
    element(&mut w, EXTENDED_OBJECT_ELEMENT, &ext);
    let oamd = parse(&w.finish("H3, [object A, extended, object B, extended]"));
    assert_tight(&oamd);
    assert!(matches!(
        oamd.elements[1].element,
        Element::ExtendedObject(_)
    ));
    assert!(matches!(oamd.elements[3].element, Element::Unknown(_)));
    assert_eq!(steps(&oamd, 1), [2, 2, 2], "the active object of A");
    assert_eq!(steps(&oamd, 0), [0, 0, 0]);
}

// ---------------------------------------------------------------------------
// H4: oa_md_version_bits (clause 5.6.0.1)
// ---------------------------------------------------------------------------

/// A one-object payload that is valid under the version-0 syntax, declaring
/// `oa_md_version_bits` 1. Clause 5.6.0.1: the field "determines the OAMD
/// syntax version"; V1.2.1 defines one syntax and says nothing of others.
fn h4_payload() -> Vec<u8> {
    let mut w = W::default();
    header(&mut w, 1, 1, 1);
    element(&mut w, OBJECT_ELEMENT, &one_object_element());
    w.finish("H4, oa_md_version_bits 1")
}

/// Option D: the payload is read with the version-0 syntax, and says it is of
/// another version.
#[test]
fn h4_option_d_another_version_is_read_and_says_so() {
    let oamd = parse(&h4_payload());
    assert_eq!(oamd.version, 1);
    assert!(!oamd.version_is_known());
    assert!(oamd.object_element().is_some());
    assert_tight(&oamd);
    let mut v0 = W::default();
    header(&mut v0, 0, 1, 1);
    element(&mut v0, OBJECT_ELEMENT, &one_object_element());
    assert!(parse(&v0.finish("H4 control, oa_md_version_bits 0")).version_is_known());
}

/// Option D, the other half: `verify` names the version in a rule of its own
/// in both catalogs. The rules document is generated from the catalogs, so the
/// rule is there when it exists; the engine raises it (`scan.rs`, `eac3.rs`).
#[test]
fn h4_option_d_verify_has_a_rule_for_the_version() {
    let oamd = parse(&h4_payload());
    assert_eq!(oamd.version, 1);
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/conformance-rules.md");
    let rules = std::fs::read_to_string(&path).expect("the rules document");
    assert!(rules.contains("| `evo.oamd_version` |"), "TrueHD catalog");
    assert!(rules.contains("| `oamd.version` |"), "AC-3 family catalog");
}

// ---------------------------------------------------------------------------
// H5: object_size_idx 3 (table 17) and an extended element before the object
// element (standard silent)
// ---------------------------------------------------------------------------

/// Two dynamic objects, two blocks. Object 0: block 0 full with
/// `object_size_idx` 1 and `object_size_bits` 31 (table 17 and clause
/// 5.6.1.2.2: 31 / 31 = 1 on all three axes); block 1 reuses the basic info
/// (table 28, status 2) and is a mixed render update (table 29, status 3)
/// whose `obj_render_info[]` names the size alone (bit 2, `0b0100`),
/// `object_size_idx` 3 --
/// "Reserved" in table 17,
/// for which clause 5.5.11 reads no further bits -- and `b_object_snap` 1.
/// Object 1 is an ordinary object at x = 10 that reuses both in block 1.
fn h5_size_payload() -> Vec<u8> {
    let mut o = W::default();
    timing(&mut o, 2);
    // object 0, block 0
    o.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    o.f("object_gain_idx", 2, 0, "5.5.10, table 18");
    o.f("b_default_object_priority", 1, 1, "5.5.10, 5.6.1.3.1");
    render_full_block_0(&mut o, 31, Some(31));
    o.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");
    // object 0, block 1
    o.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    o.f("object_basic_info_status_idx", 2, 0b10, "5.5.9, table 28");
    o.f("object_render_info_status_idx", 2, 0b11, "5.5.9, table 29");
    o.f("obj_render_info[]", 4, 0b0100, "5.5.11, measured bit order");
    o.f("object_size_idx", 2, 3, "5.5.11, table 17 (Reserved)");
    o.f("b_object_snap", 1, 1, "5.5.11, 5.6.1.5.1");
    o.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");
    // object 1, block 0
    plain_block_0(&mut o, 10);
    // object 1, block 1
    o.f("b_object_not_active", 1, 0, "5.5.9, 5.6.4.6");
    o.f("object_basic_info_status_idx", 2, 0b10, "5.5.9, table 28");
    o.f("object_render_info_status_idx", 2, 0b10, "5.5.9, table 29");
    o.f("b_additional_table_data_exists", 1, 0, "5.5.9, 5.6.4.10");

    let mut w = W::default();
    header(&mut w, 0, 2, 1);
    element(&mut w, OBJECT_ELEMENT, &o);
    w.finish("H5, object_size_idx 3 in a mixed update")
}

/// What both continuing options share: the size field took no bits, the snap
/// after it is read, and object 1 is all there.
fn h5_size_continues(oamd: &Oamd) {
    assert_tight(oamd);
    let objects = &oamd.object_element().expect("an object element").objects;
    assert_eq!(
        objects[0][0].render.size,
        [1.0, 1.0, 1.0],
        "table 17, index 1"
    );
    assert_eq!(objects[0][1].render_status, Status::Mixed);
    assert!(objects[0][1].render.snap, "the field after the size");
    assert_eq!(
        objects[1][1].render.position_code[0], 10,
        "object 1 survives"
    );
}

/// Option B: reading goes on; the reserved size reads as table 29's default,
/// 0 on every axis.
#[test]
fn h5_option_b_a_reserved_size_reads_as_the_default() {
    let oamd = parse(&h5_size_payload());
    h5_size_continues(&oamd);
    let objects = &oamd.object_element().expect("an object element").objects;
    assert_eq!(objects[0][1].render.size, [0.0, 0.0, 0.0]);
    assert!(objects[0][1].render.size_reserved, "flagged");
    assert!(!objects[0][0].render.size_reserved, "a coded size is not");
    assert!(!objects[1][1].render.size_reserved);
    assert_eq!(
        oamd.gain_and_size_counts().sized,
        1,
        "block 0 of object 0 only"
    );
}

/// One dynamic object, one block, the extended object element first and the
/// object element after it.
fn h5_order_payload() -> Vec<u8> {
    let mut w = W::default();
    header(&mut w, 0, 1, 2);
    element(
        &mut w,
        EXTENDED_OBJECT_ELEMENT,
        &ext_precision_element_for_one_active_object(),
    );
    element(&mut w, OBJECT_ELEMENT, &one_object_element());
    w.finish("H5, [extended, object]")
}

/// Option B: an extended element with no object element before it is kept as
/// bytes (as an element of unknown id is), and the object element is read.
#[test]
fn h5_option_b_an_extended_element_first_is_kept_unread() {
    let oamd = parse(&h5_order_payload());
    assert!(matches!(oamd.elements[0].element, Element::Unknown(_)));
    assert!(oamd.object_element().is_some());
    assert!(oamd.extended_object_element().is_none());
}
