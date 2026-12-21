//! Round 8, WP4: known answers for the metadata the outputs carry.
//!
//! - KA-14: a 7.1.4 bed. The payload parses to its twelve channels, a DAMF
//!   set takes them (Tfl, Tfr, Tbl and Tbr under the ids above the ten-slot
//!   layout) and the Dolby Atmos master ADM profile, whose bed ends at 7.1.2
//!   (Dolby ADM profile table 16), refuses the first channel it has no label
//!   for, Tfl. Today's behaviour, held.
//! - The default DAMF set is the same with and without a trim element of
//!   `global_trim_mode` 2: no `trimMode`, the same bytes, the configurations
//!   counted as dropped. Writing them is opt-in (`DamfOptions::trim`) and
//!   the default may not move (round 8, K13).
//! - KA-12: the opt-in `trimMode` block: the nine configurations by index,
//!   every field of a configuration under the name Dolby's encoders read
//!   (round 8, M9.21 B), a disabled configuration and `global_trim_mode` 1
//!   as `autoTrim: false`, and the ledger counting only what is not
//!   carried.
//!
//! Every payload is written bit by bit below from the syntax of ETSI TS 103
//! 420 V1.2.1 clause 5.5, not by `oadec-synth` and not copied from any
//! encoder's output, and its bytes must equal the hex beside it, which an
//! independent rebuild (a standard-library Python script outside the
//! repository, from the same field tables) printed. A test vector for oadec,
//! never one a Dolby decoder is claimed to accept.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oadec_emdf::oamd::{BedChannel, Oamd, TrimConfig};
use oadec_spatial::program::bed_channel_id;
use oadec_spatial::{
    AdmError, AdmOptions, AdmWriter, DamfOptions, DamfWriter, LossKind, LossLedger, Program,
    Timeline,
};

// ---------------------------------------------------------------------------
// The bit writer and the payloads.

#[derive(Default, Clone)]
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

/// `oa_element_md()` (clause 5.5.4) without alternates: the id, the size in
/// one group of `variable_bits_max(4, 4)`, `b_discard_unknown_element` 0,
/// the body, zeros to the declared size.
fn element(id: u64, body: &Bits) -> Bits {
    let inner = 1 + body.0.len();
    let size = inner.div_ceil(8);
    let mut b = Bits::default();
    b.push(4, id); // oa_element_id_idx
    b.push(4, size as u64 - 1); // oa_element_size_bits
    b.push(1, 0); // b_read_more
    b.push(1, 0); // b_discard_unknown_element
    b.append(body);
    for _ in inner..size * 8 {
        b.push(1, 0); // padding
    }
    b
}

/// `md_update_info()` (clauses 5.5.6, 5.5.7): sample offset code 0, one
/// block at block offset 0 with ramp code 2 (1536 samples); then
/// `b_reserved_data_not_present` 1 (clause 5.5.5).
fn timing() -> Bits {
    let mut b = Bits::default();
    b.push(2, 0); // sample_offset_code
    b.push(3, 0); // num_obj_info_blocks_bits: one block
    b.push(6, 0); // block_offset_factor_bits
    b.push(2, 2); // ramp_duration_code: 1536
    b.push(1, 1); // b_reserved_data_not_present
    b
}

/// `object_info_block(0)` (clause 5.5.9) of an object in a bed or an ISF:
/// active, the basic info of block 0 (gain index 0, 0 dB, table 18; the
/// default priority), no render info (clause 5.6.4.8), no table data.
fn bed_block() -> Bits {
    let mut b = Bits::default();
    b.push(1, 0); // b_object_not_active
    b.push(2, 0); // object_gain_idx: 0 dB
    b.push(1, 1); // b_default_object_priority
    b.push(1, 0); // b_additional_table_data_exists
    b
}

/// `object_info_block(0)` of a dynamic object: the basic info as above and
/// all of the render info: x 10, y 31, z +0, no distance, zone 0, elevation
/// on, size index 0, no screen reference, no snap; no table data.
fn dynamic_block() -> Bits {
    let mut b = Bits::default();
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
    b
}

/// `object_audio_metadata_payload()` (clause 5.5.2): version 0, the object
/// count, the programme assignment, no alternates, the elements, zeros to
/// the byte.
fn payload(objects: u64, program: &Bits, elements: &[Bits]) -> Vec<u8> {
    let mut w = Bits::default();
    w.push(2, 0); // oa_md_version_bits
    w.push(5, objects - 1); // object_count_bits
    w.append(program);
    w.push(1, 0); // b_alternate_object_data_present
    w.push(4, elements.len() as u64); // oa_element_count_bits
    for e in elements {
        w.append(e);
    }
    w.bytes()
}

/// `program_assignment()` (clause 5.5.3) of one dynamic object and no LFE.
fn one_dynamic_object() -> Bits {
    let mut b = Bits::default();
    b.push(1, 1); // b_dyn_object_only_program
    b.push(1, 0); // b_lfe_present
    b
}

/// The one dynamic object's object element.
fn dynamic_object_element() -> Bits {
    let mut body = timing();
    body.append(&dynamic_block());
    element(1, &body)
}

/// `bed_channel_assignment[]` (clause 5.6.1.1.4, table 12) is sent from
/// element 0 (LFE2) to element 9 (L/R), so element `k` of the ten is bit
/// `9 - k` of the value: L/R bit 0, C 1, LFE 2, Ls/Rs 3, Lb/Rb 4, Tfl/Tfr
/// 5, Tsl/Tsr 6, Tbl/Tbr 7, Lw/Rw 8, LFE2 9.
const BED_714: u64 = 0b00_1011_1111;

/// KA-14: one standard bed instance of 7.1.4, `b_bed_chan_distribute` 1,
/// beds only (`content_description[]` 0b0001: element 3, beds, is bit 0
/// of the four, table 11a): twelve objects, each in the bed.
fn bed_714() -> Vec<u8> {
    let mut program = Bits::default();
    program.push(1, 0); // b_dyn_object_only_program
    program.push(4, 0b0001); // content_description[]: beds
    program.push(1, 1); // b_bed_chan_distribute
    program.push(1, 0); // b_multiple_bed_instances_present
    program.push(1, 0); // b_lfe_only
    program.push(1, 1); // b_standard_chan_assign
    program.push(10, BED_714); // bed_channel_assignment[]
    let mut body = timing();
    for _ in 0..12 {
        body.append(&bed_block());
    }
    payload(12, &program, &[element(1, &body)])
}

/// `trim_balance_presence[]` (clause 5.6.5.5, table 34) is sent from
/// element 0 (listener balance) to element 4 (centre), so element `k` of
/// the five is bit `4 - k` of the value.
const CENTRE: u64 = 0b00001;
const SURROUND: u64 = 0b00010;
const HEIGHT: u64 = 0b00100;
const TOP_BOTTOM: u64 = 0b01000;
const LISTENER: u64 = 0b10000;

/// One configuration of a trim element of `global_trim_mode` 2.
#[derive(Clone, Copy, Default)]
struct Cfg {
    /// `b_default_trim` 1: nothing else is sent.
    default: bool,
    /// `b_disable_trim` 1: nothing else is sent.
    disabled: bool,
    centre: Option<u64>,
    surround: Option<u64>,
    height: Option<u64>,
    /// `bal3D_Y_sign_tb_code` and `bal3D_Y_amount_tb`.
    top_bottom: Option<(u64, u64)>,
    /// `bal3D_Y_sign_lis_code` and `bal3D_Y_amount_lis`.
    listener: Option<(u64, u64)>,
}

const DEFAULT: Cfg = Cfg {
    default: true,
    disabled: false,
    centre: None,
    surround: None,
    height: None,
    top_bottom: None,
    listener: None,
};

/// `trim_element()` (clause 5.5.12): `warp_mode` 1 (what an output that
/// names none reads as, so no warp mode is lost), the two reserved bits 0,
/// `global_trim_mode` 2, the nine configurations,
/// `b_disable_trim_per_obj` 0.
fn trim_element(configs: &[Cfg; 9]) -> Bits {
    let mut b = Bits::default();
    b.push(2, 1); // warp_mode
    b.push(2, 0); // reserved
    b.push(2, 2); // global_trim_mode: custom
    for c in configs {
        if c.default {
            b.push(1, 1); // b_default_trim
            continue;
        }
        b.push(1, 0); // b_default_trim
        if c.disabled {
            b.push(1, 1); // b_disable_trim
            continue;
        }
        b.push(1, 0); // b_disable_trim
        let presence = c.centre.map_or(0, |_| CENTRE)
            | c.surround.map_or(0, |_| SURROUND)
            | c.height.map_or(0, |_| HEIGHT)
            | c.top_bottom.map_or(0, |_| TOP_BOTTOM)
            | c.listener.map_or(0, |_| LISTENER);
        b.push(5, presence); // trim_balance_presence[]
        for code in [c.centre, c.surround, c.height].into_iter().flatten() {
            b.push(4, code); // trim_centre, trim_surround, trim_height
        }
        for (sign, amount) in [c.top_bottom, c.listener].into_iter().flatten() {
            b.push(1, sign); // bal3D_Y_sign_*_code
            b.push(4, amount); // bal3D_Y_amount_*
        }
    }
    b.push(1, 0); // b_disable_trim_per_obj
    b
}

/// One dynamic object, and a trim element of `global_trim_mode` `mode`, 0
/// (table 33: the default trims) or 1 (the trims disabled), which sends no
/// configuration: `warp_mode` 1, the reserved bits 0,
/// `b_disable_trim_per_obj` 0.
fn with_mode(mode: u64) -> Vec<u8> {
    assert!(mode < 2, "a mode without configurations");
    let mut trim = Bits::default();
    trim.push(2, 1); // warp_mode
    trim.push(2, 0); // reserved
    trim.push(2, mode); // global_trim_mode
    trim.push(1, 0); // b_disable_trim_per_obj
    payload(
        1,
        &one_dynamic_object(),
        &[dynamic_object_element(), element(2, &trim)],
    )
}

fn with_mode_1() -> Vec<u8> {
    with_mode(1)
}

/// One dynamic object, and a trim element of the configurations given.
fn with_trim(configs: &[Cfg; 9]) -> Vec<u8> {
    payload(
        1,
        &one_dynamic_object(),
        &[dynamic_object_element(), element(2, &trim_element(configs))],
    )
}

/// The same object and no trim element: KA-1 payload 1 of
/// `ledger_known_answers.rs`.
fn without_trim() -> Vec<u8> {
    payload(1, &one_dynamic_object(), &[dynamic_object_element()])
}

/// Table 35 (centre) and tables 36 and 37 (surround, height) by code. The
/// configuration `k` of the index vector carries a centre trim that no
/// other one carries, so that a configuration written under another's name
/// shows. Configuration 4 carries code 14 (-15 dB by measurement), and
/// configuration 1 a surround trim of code 6 (-3 dB).
const INDEX_CENTRE: [u64; 9] = [4, 5, 6, 7, 14, 8, 9, 10, 11];

fn index_configs() -> [Cfg; 9] {
    let mut c = INDEX_CENTRE.map(|code| Cfg {
        default: false,
        centre: Some(code),
        ..DEFAULT
    });
    c[1].surround = Some(6);
    c
}

/// Configuration 8 only: height code 8 (-6 dB, table 37), top/bottom
/// balance sign code 1 (towards the back, table 38) and amount 7, listener
/// balance sign code 0 (towards the front) and amount 3.
fn height_balance_configs() -> [Cfg; 9] {
    let mut c = [DEFAULT; 9];
    c[8] = Cfg {
        default: false,
        height: Some(8),
        top_bottom: Some((1, 7)),
        listener: Some((0, 3)),
        ..DEFAULT
    };
    c
}

/// Configuration 0 disabled, and configuration 8 with a centre trim of code
/// 6 (-3 dB, table 35) beside the height trim and the balances of
/// [`height_balance_configs`].
fn partial_configs() -> [Cfg; 9] {
    let mut c = height_balance_configs();
    c[8].centre = Some(6);
    c[0] = Cfg {
        default: false,
        disabled: true,
        ..DEFAULT
    };
    c
}

/// The centre codes [`INDEX_CENTRE`] leaves out, the four that raise the
/// centre and the last: table 35 gives codes 0 to 3 as +6, +3, +1.5 and
/// +0.75 dB and code 15 as -36 dB. Configurations 0 to 4 carry them; the
/// rest are default.
const EDGE_CENTRE: [u64; 5] = [0, 1, 2, 3, 15];

fn centre_edge_configs() -> [Cfg; 9] {
    let mut c = [DEFAULT; 9];
    for (k, code) in EDGE_CENTRE.into_iter().enumerate() {
        c[k] = Cfg {
            default: false,
            centre: Some(code),
            ..DEFAULT
        };
    }
    c
}

/// Configuration 0 neither at its default nor disabled, with nothing
/// present (`trim_balance_presence[]` 0), and configuration 8 with a centre
/// trim of code 6 (-3 dB, table 35) and a surround trim of code 2, which
/// table 36 reserves.
fn reserved_configs() -> [Cfg; 9] {
    let mut c = [DEFAULT; 9];
    c[0] = Cfg {
        default: false,
        ..DEFAULT
    };
    c[8] = Cfg {
        default: false,
        centre: Some(6),
        surround: Some(2),
        ..DEFAULT
    };
    c
}

/// Configuration 7 with a height trim of code 0 alone, and configuration 8
/// with a centre trim of code 6 (-3 dB, table 35) and a height trim of code
/// 3: table 37 reserves the height codes 0 to 3, the two ends here.
fn height_reserved_configs() -> [Cfg; 9] {
    let mut c = [DEFAULT; 9];
    c[7] = Cfg {
        default: false,
        height: Some(0),
        ..DEFAULT
    };
    c[8] = Cfg {
        default: false,
        centre: Some(6),
        height: Some(3),
        ..DEFAULT
    };
    c
}

// ---------------------------------------------------------------------------
// The independent rebuild's bytes (`r8_vectors.py`).

const KA14_HEX: &str = "16192fc232000a2108421084210840";
const KA12_INDEX_HEX: &str = "01085400144a7e01005a240501ab01602e0780c01903406c";
const KA12_HEIGHT_BALANCE_HEX: &str = "01085400144a7e01004825fe722e30";
const KA12_PARTIAL_HEX: &str = "01085400144a7e01004a24ff3ad17180";
const KA12_RESERVED_HEX: &str = "01085400144a7e0100482403f83620";
const KA12_HEIGHT_RESERVED_HEX: &str = "01085400144a7e01004a25fc20056300";
const KA12_MODE_1_HEX: &str = "01085400144a7e01004022";
const KA12_MODE_0_HEX: &str = "01085400144a7e01004020";
const KA12_CENTRE_EDGES_HEX: &str = "01085400144a7e010050240400881202607fc0";
const WITHOUT_TRIM_HEX: &str = "01045400144a7e0100";

/// The bytes, held to the independent rebuild, and parsed.
fn parsed(bytes: &[u8], independent: &str) -> Oamd {
    assert_eq!(hex(bytes), independent, "the independent rebuild");
    Oamd::parse(bytes).unwrap_or_else(|e| panic!("{independent}: {e}"))
}

// ---------------------------------------------------------------------------
// Writing a set.

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-r8-metadata-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What a DAMF set holds: the `.atmos` header, the `.atmos.metadata`
/// events, and the ledger of the timeline and the writer together.
struct Set {
    atmos: String,
    metadata: Vec<u8>,
    losses: LossLedger,
}

/// The payloads at 0, 1536, 3072 … through a timeline told what the output
/// signals into a DAMF set, two frames of silence a payload.
fn damf_set(dir: &Path, name: &str, payloads: &[Oamd], options: &DamfOptions) -> Set {
    let program = Program::from_oamd(&payloads[0]);
    let mut w = DamfWriter::create(dir, name, &program, 48_000, options).expect("a DAMF set");
    let mut t = Timeline::new(false);
    t.signalled_warp = options.warp_mode;
    t.signalled_trim.clone_from(&options.trim);
    for (k, p) in payloads.iter().enumerate() {
        t.push(p, k as u64 * 1536, 0, |e| w.push_event(e).unwrap())
            .unwrap_or_else(|e| panic!("payload {k}: {e}"));
    }
    let elements = program.elements();
    let rows = vec![vec![0i32; elements]; 2 * 1536 * payloads.len()];
    w.write_frames(rows.iter().map(Vec::as_slice), elements)
        .unwrap();
    let summary = w.finish().unwrap();
    let mut losses = t.losses.clone();
    losses.merge(&summary.losses);
    Set {
        atmos: std::fs::read_to_string(dir.join(format!("{name}.atmos"))).unwrap(),
        metadata: std::fs::read(dir.join(format!("{name}.atmos.metadata"))).unwrap(),
        losses,
    }
}

// ---------------------------------------------------------------------------
// The vectors.

/// KA-14. The payload, by hand:
///
/// | field (clause)                                   | value               |
/// |--------------------------------------------------|---------------------|
/// | `object_count_bits` (5.5.2)                      | 11: twelve objects  |
/// | `b_dyn_object_only_program` (5.5.3)              | 0                   |
/// | `content_description[]` (5.6.0.7, table 11a)     | 0b0001: beds        |
/// | `b_bed_chan_distribute`, multiple instances      | 1, 0                |
/// | `b_lfe_only`, `b_standard_chan_assign`           | 0, 1                |
/// | `bed_channel_assignment[]` (5.6.1.1.4, table 12) | 0x0bf: 7.1.4        |
/// | one object element of twelve bed blocks          | 10 bytes            |
///
/// The order of the twelve channels is the parser's (L first, as
/// `docs/oamd.md` describes it); the standard's "starting with bit 0" does
/// not settle it and no measurement has (an assumption, held here as what
/// the code does today).
#[test]
fn ka14_a_714_bed_parses_goes_to_damf_and_is_refused_by_the_adm_profile() {
    let oamd = parsed(&bed_714(), KA14_HEX);
    use BedChannel::{C, L, LFE, Lb, Ls, R, Rb, Rs, Tbl, Tbr, Tfl, Tfr, Tsl, Tsr};
    let order = [L, R, C, LFE, Ls, Rs, Lb, Rb, Tfl, Tfr, Tbl, Tbr];
    let program = Program::from_oamd(&oamd);
    assert_eq!(program.beds, vec![order.to_vec()]);
    assert_eq!((program.isf_objects, program.dynamic_objects), (0, 0));
    assert!(oamd.program.bed_chan_distribute);

    // The ADM profile has no label above 7.1.2: the first channel it cannot
    // carry is refused by name, conformed bed or not, before anything is
    // written.
    let dir = temp_dir("ka14");
    for bed_conform in [true, false] {
        let options = AdmOptions {
            bed_conform,
            ..AdmOptions::default()
        };
        let refused = AdmWriter::create(&dir.join("a.wav"), &program, 48_000, &options);
        assert!(
            matches!(refused, Err(AdmError::UnsupportedBedChannel(Tfl))),
            "bed_conform {bed_conform}: {refused:?}"
        );
    }

    // A DAMF set takes the bed: the ten of 7.1.2 and the four heights, in
    // the order Dolby's encoder takes (Lfh and Rfh before Lts and Rts;
    // round 8, M9.23), and loses the distribution flag (once).
    let set = damf_set(&dir, "d", &[oamd], &DamfOptions::default());
    let ids: Vec<String> = [L, R, C, LFE, Ls, Rs, Lb, Rb, Tfl, Tfr, Tsl, Tsr, Tbl, Tbr]
        .iter()
        .map(|&ch| bed_channel_id(ch).to_string())
        .collect();
    let line = format!("    scBedConfiguration: [{}]\n", ids.join(", "));
    assert!(set.atmos.contains(&line), "{line}{}", set.atmos);
    assert_eq!(set.losses.count(LossKind::BedDistributeDropped), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The default set writes no `trimMode`: a stream with a trim element of
/// `global_trim_mode` 2 makes the same `.atmos` and `.atmos.metadata`, byte
/// for byte, as the same stream without one, and the configurations are
/// counted as dropped, once per change (KA-2). Writing them is opt-in.
#[test]
fn default_damf_ignores_trim_configs() {
    let trimmed = [
        parsed(&with_trim(&index_configs()), KA12_INDEX_HEX),
        parsed(&with_trim(&index_configs()), KA12_INDEX_HEX),
        parsed(
            &with_trim(&height_balance_configs()),
            KA12_HEIGHT_BALANCE_HEX,
        ),
    ];
    let plain = [
        parsed(&without_trim(), WITHOUT_TRIM_HEX),
        parsed(&without_trim(), WITHOUT_TRIM_HEX),
        parsed(&without_trim(), WITHOUT_TRIM_HEX),
    ];
    let dir = temp_dir("default-trim");
    let with = damf_set(&dir, "with", &trimmed, &DamfOptions::default());
    let without = damf_set(&dir, "without", &plain, &DamfOptions::default());
    assert!(!with.atmos.contains("trimMode"), "{}", with.atmos);
    assert_eq!(
        with.atmos.replace("with.atmos", "without.atmos"),
        without.atmos
    );
    assert_eq!(with.metadata, without.metadata);
    assert_eq!(with.losses.count(LossKind::TrimConfigDropped), 2);
    assert_eq!(without.losses.count(LossKind::TrimConfigDropped), 0);
    // and nothing else differs
    let others = |l: &LossLedger| -> BTreeMap<LossKind, u64> {
        l.iter()
            .filter(|(kind, _)| *kind != LossKind::TrimConfigDropped)
            .collect()
    };
    assert_eq!(others(&with.losses), others(&without.losses));
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// KA-12: the trim configurations, written on request (`--trim-mode stream`).
//
// The nested block is the one Dolby's encoder was measured to read (round 7,
// M8.3, docs/audit/evidence/round-7-2026-11/m8-trim-extprec.json): under the
// presentation, `trimMode:`, one entry per configuration by name, the
// fields of the configuration under it. Nine masters, each with a centre
// trim in one configuration, came back as a trim element carrying it at
// index 3 * heights + surrounds (c1 ... c9 at 0, 3, 6, 1, 4, 7, 2, 5, 8),
// `centerTrim` and `surroundTrim` by those names. A configuration left at
// its default is not written (`b_default_trim`: what the masters did).
//
// Round 8, M9.21 part B, gave the other fields, through both of Dolby's
// encoders (TrueHD and E-AC-3 JOC), each master's value read back from the
// stream: `heightTrim` in dB (table 37; -6 came back as code 8),
// `frontBackBalanceOverheadFloor` and `frontBackBalanceListener` as a
// signed fraction, `(amount + 1) / 16` with sign code 1 positive (+0.5
// came back as sign 1, amount 7; -0.5 as 0, 7; +0.25 as 1, 3; -0.75 as 0,
// 11), and `autoTrim: false` with nothing else as `b_disable_trim`, nine of
// them as `global_trim_mode` 1.

/// The configuration names DAMF reads, by trim element index (M8.3): the
/// index is 3 * heights + surrounds, surrounds and heights each No, Some,
/// Many.
const CONFIG_NAMES: [&str; 9] = [
    "NoSurroundsNoHeights",
    "SomeSurroundsNoHeights",
    "ManySurroundsNoHeights",
    "NoSurroundsSomeHeights",
    "SomeSurroundsSomeHeights",
    "ManySurroundsSomeHeights",
    "NoSurroundsManyHeights",
    "SomeSurroundsManyHeights",
    "ManySurroundsManyHeights",
];

/// The `trimMode` block of a `.atmos` header as {configuration: {field:
/// value}}, and the header without it. The block is the line
/// `    trimMode:` (the presentation's indent) and every line indented
/// deeper after it.
fn trim_block(atmos: &str) -> (BTreeMap<String, BTreeMap<String, String>>, String) {
    let mut block = BTreeMap::new();
    let mut rest = String::new();
    let mut inside = false;
    let mut config = String::new();
    let mut found = false;
    for line in atmos.lines() {
        let indent = line.len() - line.trim_start().len();
        if line == "    trimMode:" {
            assert!(!found, "one trimMode block: {atmos}");
            inside = true;
            found = true;
            continue;
        }
        if inside && indent > 4 {
            let (key, value) = line.trim().split_once(':').expect("key: value");
            if indent == 6 {
                assert_eq!(value, "", "a configuration line: {line}");
                config = key.to_string();
                block.insert(config.clone(), BTreeMap::new());
            } else {
                assert_eq!(indent, 8, "a field line: {line}");
                block
                    .get_mut(&config)
                    .expect("a field under a configuration")
                    .insert(key.to_string(), value.trim().to_string());
            }
            continue;
        }
        inside = false;
        rest.push_str(line);
        rest.push('\n');
    }
    assert!(found, "no trimMode block in the header\n{atmos}");
    (block, rest)
}

fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// The set of `payloads` written with the trim configurations of the first
/// one, as `--trim-mode stream` would ask, and the default set of the same
/// payloads.
fn opt_in_and_default(tag: &str, payloads: &[Oamd]) -> (Set, Set) {
    let dir = temp_dir(tag);
    let trim = oadec_spatial::program::declared_trim(&payloads[0]);
    assert!(trim.is_some(), "a trim element of global_trim_mode 1 or 2");
    let opt_in = damf_set(
        &dir,
        "t",
        payloads,
        &DamfOptions {
            trim,
            ..DamfOptions::default()
        },
    );
    let default = damf_set(&dir, "t", payloads, &DamfOptions::default());
    std::fs::remove_dir_all(&dir).unwrap();
    (opt_in, default)
}

/// KA-12: the nine configurations under their names, by index. Each
/// configuration carries a centre trim no other carries (table 35, codes 4
/// to 11 and 14), so a configuration written under another's name shows.
/// Configuration 4 carries code 14, decoded as -15 dB. Configuration 1
/// adds a surround trim, code 6 (-3 dB, table 36).
///
/// | index | configuration            | centre code | centerTrim | surroundTrim |
/// |-------|--------------------------|-------------|------------|--------------|
/// | 0     | NoSurroundsNoHeights     | 4           | -0.75      |              |
/// | 1     | SomeSurroundsNoHeights   | 5           | -1.5       | -3           |
/// | 2     | ManySurroundsNoHeights   | 6           | -3         |              |
/// | 3     | NoSurroundsSomeHeights   | 7           | -4.5       |              |
/// | 4     | SomeSurroundsSomeHeights | 14          | -15        |              |
/// | 5     | ManySurroundsSomeHeights | 8           | -6         |              |
/// | 6     | NoSurroundsManyHeights   | 9           | -7.5       |              |
/// | 7     | SomeSurroundsManyHeights | 10          | -9         |              |
/// | 8     | ManySurroundsManyHeights | 11          | -10.5      |              |
///
/// The rest of the header is the default header, byte for byte.
#[test]
fn ka12_trim_mode_stream_writes_the_nine_configurations_by_index() {
    let payloads = [parsed(&with_trim(&index_configs()), KA12_INDEX_HEX)];
    let (opt_in, default) = opt_in_and_default("ka12-index", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let centre = [
        "-0.75", "-1.5", "-3", "-4.5", "-15", "-6", "-7.5", "-9", "-10.5",
    ];
    let mut want = BTreeMap::new();
    for (index, name) in CONFIG_NAMES.iter().enumerate() {
        let mut f = vec![("centerTrim", centre[index])];
        if index == 1 {
            f.push(("surroundTrim", "-3"));
        }
        want.insert((*name).to_string(), fields(&f));
    }
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.metadata, default.metadata);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 0);
}

#[test]
fn damf_preserves_an_explicit_trim_in_db() {
    let dir = temp_dir("explicit-trim");
    let payloads = [parsed(&with_trim(&index_configs()), KA12_INDEX_HEX)];
    for db in [-16.0, -15.0] {
        let options = DamfOptions {
            trim: Some(vec![TrimConfig {
                centre_db: Some(db),
                surround_db: Some(db),
                height_db: Some(db),
                ..TrimConfig::default()
            }]),
            ..DamfOptions::default()
        };
        let set = damf_set(&dir, &format!("trim{db}"), &payloads, &options);
        for field in ["centerTrim", "surroundTrim", "heightTrim"] {
            assert!(set.atmos.contains(&format!("        {field}: {db}\n")));
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// KA-12, the centre codes the index vector leaves out (review of stop 2,
/// B6), written with table 35's values. No Dolby measurement read these
/// codes back, so the values are the published table's.
///
/// | index | centre code | centerTrim |
/// |-------|-------------|------------|
/// | 0     | 0           | 6          |
/// | 1     | 1           | 3          |
/// | 2     | 2           | 1.5        |
/// | 3     | 3           | 0.75       |
/// | 4     | 15          | -36        |
#[test]
fn ka12_the_centre_codes_at_the_edges_of_table_35() {
    let payloads = [parsed(
        &with_trim(&centre_edge_configs()),
        KA12_CENTRE_EDGES_HEX,
    )];
    let (opt_in, default) = opt_in_and_default("ka12-edges", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want: BTreeMap<String, BTreeMap<String, String>> = ["6", "3", "1.5", "0.75", "-36"]
        .iter()
        .enumerate()
        .map(|(k, db)| (CONFIG_NAMES[k].to_string(), fields(&[("centerTrim", db)])))
        .collect();
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 0);
}

/// KA-12, the other fields of a configuration: height trim and the two
/// balances, in configuration 8 alone, under the names and in the form
/// Dolby's encoders were measured to read (round 8, M9.21 B). The balance
/// is `(amount + 1) / 16`, positive for sign code 1 (towards the back,
/// table 38). Nothing is lost: the set carries the configuration.
///
/// | field              | coded             | written                            |
/// |--------------------|-------------------|------------------------------------|
/// | trim_height        | code 8 (table 37) | heightTrim: -6                     |
/// | top/bottom balance | sign 1, amount 7  | frontBackBalanceOverheadFloor: 0.5 |
/// | listener balance   | sign 0, amount 3  | frontBackBalanceListener: -0.25    |
#[test]
fn ka12_height_and_balance_are_written_under_the_names_dolby_reads() {
    let payloads = [parsed(
        &with_trim(&height_balance_configs()),
        KA12_HEIGHT_BALANCE_HEX,
    )];
    let (opt_in, default) = opt_in_and_default("ka12-balance", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want = BTreeMap::from([(
        CONFIG_NAMES[8].to_string(),
        fields(&[
            ("heightTrim", "-6"),
            ("frontBackBalanceOverheadFloor", "0.5"),
            ("frontBackBalanceListener", "-0.25"),
        ]),
    )]);
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.metadata, default.metadata);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 0);
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 1);
}

/// KA-12, a disabled configuration (`b_disable_trim`) is written as
/// `autoTrim: false` and nothing else (M9.21 B: such a master came back
/// disabled), beside configuration 8 with every field it carries. The set
/// carries both, so nothing is counted.
///
/// | index | configuration            | coded                        | written                                  |
/// |-------|--------------------------|------------------------------|------------------------------------------|
/// | 0     | NoSurroundsNoHeights     | disabled                     | autoTrim: false                          |
/// | 8     | ManySurroundsManyHeights | centre 6, height 8, balances | centerTrim: -3, heightTrim: -6, balances |
#[test]
fn ka12_a_disabled_configuration_is_written_auto_trim_false() {
    let payloads = [
        parsed(&with_trim(&partial_configs()), KA12_PARTIAL_HEX),
        parsed(&with_trim(&partial_configs()), KA12_PARTIAL_HEX),
    ];
    let (opt_in, default) = opt_in_and_default("ka12-disabled", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want = BTreeMap::from([
        (
            CONFIG_NAMES[0].to_string(),
            fields(&[("autoTrim", "false")]),
        ),
        (
            CONFIG_NAMES[8].to_string(),
            fields(&[
                ("centerTrim", "-3"),
                ("heightTrim", "-6"),
                ("frontBackBalanceOverheadFloor", "0.5"),
                ("frontBackBalanceListener", "-0.25"),
            ]),
        ),
    ]);
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 0);
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 1);
}

/// KA-12, a configuration written in part: of configuration 8, the centre
/// trim (code 6, -3 dB) is written and the surround code 2, which table 36
/// reserves and which gives no value, is not; configuration 0, neither at
/// its default nor disabled and with nothing present, has nothing to write
/// (what a master would say of it was not measured). The set is counted as
/// dropped, once: the output does not carry all of it.
///
/// | index | configuration            | coded                           | written        |
/// |-------|--------------------------|---------------------------------|----------------|
/// | 0     | NoSurroundsNoHeights     | nothing present                 | nothing        |
/// | 8     | ManySurroundsManyHeights | centre 6, surround 2 (reserved) | centerTrim: -3 |
#[test]
fn ka12_a_configuration_is_written_in_part_and_counted() {
    let payloads = [
        parsed(&with_trim(&reserved_configs()), KA12_RESERVED_HEX),
        parsed(&with_trim(&reserved_configs()), KA12_RESERVED_HEX),
    ];
    let (opt_in, default) = opt_in_and_default("ka12-partial", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want = BTreeMap::from([(CONFIG_NAMES[8].to_string(), fields(&[("centerTrim", "-3")]))]);
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 1);
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 1);
}

/// KA-12, a reserved height code (review of stop 2b, F3): table 37
/// reserves codes 0 to 3, which give no value, so no `heightTrim` is
/// written for them. Configuration 7, whose one field is such a code, has
/// nothing to write and reads as the default; of configuration 8 the centre
/// trim is written and the height code 3 is not. The output does not carry
/// all the set says: counted once.
///
/// | index | configuration            | coded                         | written        |
/// |-------|--------------------------|-------------------------------|----------------|
/// | 7     | SomeSurroundsManyHeights | height 0 (reserved)           | nothing        |
/// | 8     | ManySurroundsManyHeights | centre 6, height 3 (reserved) | centerTrim: -3 |
#[test]
fn ka12_a_reserved_height_code_is_not_written_and_counted() {
    let payloads = [
        parsed(
            &with_trim(&height_reserved_configs()),
            KA12_HEIGHT_RESERVED_HEX,
        ),
        parsed(
            &with_trim(&height_reserved_configs()),
            KA12_HEIGHT_RESERVED_HEX,
        ),
    ];
    let (opt_in, default) = opt_in_and_default("ka12-height-reserved", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want = BTreeMap::from([(CONFIG_NAMES[8].to_string(), fields(&[("centerTrim", "-3")]))]);
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.metadata, default.metadata);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 1);
    assert_eq!(
        opt_in.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 0)]
    );
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 1);
}

/// KA-12, `global_trim_mode` 1 (table 33: the trims disabled), which
/// sends no configuration: the set writes the nine configurations, each
/// `autoTrim: false` (M9.21 B: nine such configurations came back as
/// `global_trim_mode` 1). The metadata and the ledger are those of the
/// default set: a payload of mode 1 is not counted with or without the
/// option.
#[test]
fn ka12_global_trim_mode_1_is_written_as_nine_auto_trim_false() {
    let payloads = [
        parsed(&with_mode_1(), KA12_MODE_1_HEX),
        parsed(&with_mode_1(), KA12_MODE_1_HEX),
    ];
    let (opt_in, default) = opt_in_and_default("ka12-mode-1", &payloads);
    let (block, rest) = trim_block(&opt_in.atmos);
    let want: BTreeMap<String, BTreeMap<String, String>> = CONFIG_NAMES
        .iter()
        .map(|name| ((*name).to_string(), fields(&[("autoTrim", "false")])))
        .collect();
    assert_eq!(block, want, "{}", opt_in.atmos);
    assert_eq!(rest, default.atmos);
    assert_eq!(opt_in.metadata, default.metadata);
    let all = |l: &LossLedger| -> BTreeMap<LossKind, u64> { l.iter().collect() };
    assert_eq!(all(&opt_in.losses), all(&default.losses));
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 0);
}

/// KA-12, the ledger: with the first payload's configurations written, a
/// payload that declares the same ones has lost nothing; one that declares
/// others has, once per change (as KA-2 counts). A: the index vector, B:
/// the height and balance vector.
///
/// | payload | trim | adds | why                                   |
/// |---------|------|------|---------------------------------------|
/// | 1       | A    | 0    | A is what the set says                |
/// | 2       | A    | 0    | the same                              |
/// | 3       | B    | +1   | changed, and not what the set says    |
/// | 4       | A    | 0    | changed back to what the set says     |
///
/// Total 1, at payload 3 (sample 3072). The default set counts 3 (KA-2).
#[test]
fn ka12_a_written_trim_set_is_not_counted_as_dropped() {
    let a = || parsed(&with_trim(&index_configs()), KA12_INDEX_HEX);
    let b = || {
        parsed(
            &with_trim(&height_balance_configs()),
            KA12_HEIGHT_BALANCE_HEX,
        )
    };
    let payloads = [a(), a(), b(), a()];
    let (opt_in, default) = opt_in_and_default("ka12-ledger", &payloads);
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 3);
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 1);
    assert_eq!(
        opt_in.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 3072)]
    );
}

/// KA-12, the ledger across modes (review of stop 2, B2): with a set
/// written, a payload whose trim element is of another `global_trim_mode`
/// declares something else, and what the header says is no longer what the
/// stream says. Mode 0 declares the default trims, which a header with a
/// `trimMode` block does not say; mode 1 declares the nine disabled, which
/// is not the set written. Each such change is counted once, and a change
/// back to the set written loses nothing. A: the index vector.
///
/// | payload | trim   | opt-in adds | default adds (B0)                      |
/// |---------|--------|-------------|----------------------------------------|
/// | 1       | A      | 0           | +1 (a set of mode 2 appears)           |
/// | 2       | A      | 0           | 0                                      |
/// | 3       | mode 0 | +1          | 0 (only mode 2 is counted)             |
/// | 4       | A      | 0           | 0 (the last set of mode 2 was A)       |
/// | 5       | mode 1 | +1          | 0                                      |
/// | 6       | mode 1 | 0           | 0                                      |
/// | 7       | A      | 0           | 0                                      |
///
/// Opt-in 2, at payloads 3 and 5 (samples 3072 and 6144); default 1. The
/// default count is the one the default timeline always made: the rule is
/// the opt-in output's alone.
///
/// With the nine disabled written (the first payload of mode 1), a payload
/// of mode 0 is a change the header does not carry, and A another.
///
/// | payload | trim   | opt-in adds | default adds |
/// |---------|--------|-------------|--------------|
/// | 1       | mode 1 | 0           | 0            |
/// | 2       | mode 0 | +1          | 0            |
/// | 3       | mode 1 | 0           | 0            |
/// | 4       | A      | +1          | +1           |
#[test]
fn ka12_a_change_of_trim_mode_from_a_written_set_is_counted() {
    let a = || parsed(&with_trim(&index_configs()), KA12_INDEX_HEX);
    let zero = || parsed(&with_mode(0), KA12_MODE_0_HEX);
    let one = || parsed(&with_mode_1(), KA12_MODE_1_HEX);
    let payloads = [a(), a(), zero(), a(), one(), one(), a()];
    let (opt_in, default) = opt_in_and_default("ka12-modes", &payloads);
    assert_eq!(
        opt_in.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 3072), (0, 6144)]
    );
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 2);
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 1);
    assert_eq!(
        default.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 0)]
    );

    let payloads = [one(), zero(), one(), a()];
    let (opt_in, default) = opt_in_and_default("ka12-modes-1", &payloads);
    assert_eq!(
        opt_in.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 1536), (0, 4608)]
    );
    assert_eq!(
        default.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 4608)]
    );
}

/// KA-12, the ledger when the stream leaves the set written and comes back
/// to another one (review of stop 2b, F3): each change of what a payload
/// declares is asked once whether the header carries it. A change back to
/// the set written loses nothing (above); a change back to a set the
/// header does not carry is counted again. A: the index vector, written;
/// B: the height and balance vector.
///
/// | payload | trim   | opt-in adds | default adds (B0)                  |
/// |---------|--------|-------------|------------------------------------|
/// | 1       | A      | 0           | +1 (a set of mode 2 appears)       |
/// | 2       | B      | +1          | +1 (another set)                   |
/// | 3       | mode 0 | +1          | 0 (only mode 2 is counted)         |
/// | 4       | B      | +1          | 0 (the last set of mode 2 was B)   |
///
/// Opt-in 3, at payloads 2, 3 and 4 (samples 1536, 3072 and 4608);
/// default 2, at payloads 1 and 2.
#[test]
fn ka12_a_change_back_to_a_set_not_written_is_counted_again() {
    let a = || parsed(&with_trim(&index_configs()), KA12_INDEX_HEX);
    let b = || {
        parsed(
            &with_trim(&height_balance_configs()),
            KA12_HEIGHT_BALANCE_HEX,
        )
    };
    let zero = || parsed(&with_mode(0), KA12_MODE_0_HEX);
    let payloads = [a(), b(), zero(), b()];
    let (opt_in, default) = opt_in_and_default("ka12-back-to-b", &payloads);
    assert_eq!(
        opt_in.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 1536), (0, 3072), (0, 4608)]
    );
    assert_eq!(opt_in.losses.count(LossKind::TrimConfigDropped), 3);
    assert_eq!(
        default.losses.examples(LossKind::TrimConfigDropped),
        &[(0, 0), (0, 1536)]
    );
    assert_eq!(default.losses.count(LossKind::TrimConfigDropped), 2);
}
