//! Round 6, P3, stop 1: the loss kinds no test made happen, and the reserved
//! divergence mode.
//!
//! Of the 23 kinds of `LossKind::ALL`, every one but `trim-config-dropped` is
//! made to happen by some test built from structures (`Oamd` values or
//! writer events, not payload bytes): the inline tests of `program.rs`,
//! `adm.rs` and `damf.rs`, `adm_roundtrip.rs` and `ledger_completeness.rs`.
//! `trim-config-dropped` was only ever asserted to be 0
//! (`program.rs`, `unrepresentable_semantics_are_counted_by_the_timeline`).
//! The first test below makes it happen; it passes on the code as it is.
//!
//! The second is red on purpose. TS 103 420 V1.2.1 clause 5.5.14 reads an
//! `object_div_code` when `object_div_mode` is 2 or 3, and table 40 says 3 is
//! reserved; the parser gives mode 3 the value of mode 2, and the timeline
//! counts it as a divergence. Stop 2 counts it as reserved data instead, once
//! the parser marks the mode (P1's API). The structure has no place for the
//! mark yet, so the payload below stands in for what the parser makes of
//! mode 3 today; the test is rewritten on that API and on payload bytes in
//! stop 2.
//!
//! The third part is a loss no kind names, found while taking stock of the
//! fields the writers write: a bed channel that two bed instances carry. Its
//! red test asks for a refusal or a line, and leaves the choice to stop 2.

use oadec_emdf::oamd::{
    BasicInfo, Bed, BedChannel, BlockTiming, DIVERGENCE_CODE, Element, ElementMd,
    ExtendedObjectElement, Gain, Oamd, ObjectElement, ObjectInfoBlock, ProgramAssignment,
    RenderInfo, Status, TrimConfig, TrimElement, UpdateTiming,
};
use oadec_spatial::{DamfOptions, DamfWriter, LossClass, LossLedger, Program, Timeline};

// ---------------------------------------------------------------------------
// Payloads by hand, as `ledger_completeness.rs` makes them.

fn block(in_bed: bool) -> ObjectInfoBlock {
    ObjectInfoBlock {
        not_active: false,
        in_bed_or_isf: in_bed,
        basic_status: Status::Full,
        basic: BasicInfo {
            gain: Gain::Db(0),
            priority: 1.0,
        },
        render_status: if in_bed {
            Status::Default
        } else {
            Status::Full
        },
        render: RenderInfo::DEFAULT,
        additional_table_data: Vec::new(),
    }
}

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

/// An LFE bed channel (element id 3) and one dynamic object (element id 10),
/// one update block each, with a 1536-sample ramp.
fn payload() -> Oamd {
    let objects = ObjectElement {
        timing: UpdateTiming {
            sample_offset: 0,
            blocks: vec![BlockTiming {
                block_offset_factor: 0,
                ramp_duration: 1536,
            }],
        },
        reserved: None,
        objects: vec![vec![block(true)], vec![block(false)]],
    };
    Oamd {
        version: 0,
        object_count: 2,
        program: ProgramAssignment {
            dyn_object_only: false,
            content_description: 0b0101,
            beds: vec![Bed {
                lfe_only: true,
                standard: true,
                channels: vec![BedChannel::LFE],
            }],
            dynamic_objects: 1,
            ..ProgramAssignment::default()
        },
        alternate_object_data_present: false,
        elements: vec![element_md(1, Element::Object(objects))],
        padding_bits: 0,
        padding_zero: true,
    }
}

/// Pushes the payloads at 0, 1536, 3072 … and gives the timeline.
fn run(payloads: &[Oamd]) -> Timeline {
    let mut t = Timeline::new(false);
    for (k, p) in payloads.iter().enumerate() {
        t.push(p, k as u64 * 1536, 0, |_| {})
            .unwrap_or_else(|e| panic!("payload {k}: {e}"));
    }
    t
}

/// The ledger as (report name, count), in reporting order.
fn kinds(ledger: &LossLedger) -> Vec<(&'static str, u64)> {
    ledger.iter().map(|(k, n)| (k.name(), n)).collect()
}

/// A kind's count, class and examples (element id, sample position).
type Entry = (u64, LossClass, Vec<(u32, u64)>);

/// The entry of the kind reported as `name`.
fn entry(ledger: &LossLedger, name: &str) -> Option<Entry> {
    ledger
        .iter()
        .find(|(kind, _)| kind.name() == name)
        .map(|(kind, n)| (n, kind.class(), ledger.examples(kind).to_vec()))
}

// ---------------------------------------------------------------------------
// trim-config-dropped

/// A trim element in warping, the mode the outputs read when none is
/// written, so that no warp mode is counted beside the trims.
fn trims(global_trim_mode: u8, configs: Vec<TrimConfig>) -> Element {
    Element::Trim(TrimElement {
        warp_mode: 1,
        global_trim_mode,
        configs,
        disable_per_object: None,
    })
}

fn with_trims(global_trim_mode: u8, configs: Vec<TrimConfig>) -> Oamd {
    let mut p = payload();
    p.elements
        .push(element_md(2, trims(global_trim_mode, configs)));
    p
}

/// `global_trim_mode` 2 carries nine explicit trim configurations (TS 103 420
/// clauses 5.5.12 and 5.6.5.2); no output has a place for them (`docs/oamd.md`, *What a
/// library carries*). The timeline counts them once per change of the set,
/// at the first sample of the payload, under element 0; a payload that
/// restates them, or that says 0 or 1, adds nothing. The kind is located
/// nowhere, so the line names no element.
#[test]
fn trim_configurations_are_counted_once_per_change() {
    let nine = vec![TrimConfig::default(); 9];
    let mut louder = nine.clone();
    louder[3].default_trim = false;
    louder[3].centre_db = Some(-3.0);
    // 0: counted; 1536: restated; 3072: changed, counted; 4608 and 6144: no
    // configurations; 7680: the set of 3072 again, which the timeline still
    // remembers as the last one counted
    let t = run(&[
        with_trims(2, nine.clone()),
        with_trims(2, nine),
        with_trims(2, louder.clone()),
        with_trims(0, Vec::new()),
        with_trims(1, Vec::new()),
        with_trims(2, louder.clone()),
    ]);
    assert_eq!(
        entry(&t.losses, "trim-config-dropped"),
        Some((2, LossClass::Unrepresentable, vec![(0, 0), (0, 3072)])),
        "{:?}",
        kinds(&t.losses)
    );
    assert_eq!(
        kinds(&t.losses),
        [("trim-config-dropped", 2)],
        "nothing else: the warp mode is the one read"
    );
    assert!(!t.losses.declared_loss(), "the exit code stays 0");
    assert_eq!(
        t.losses.lines("damf"),
        ["damf: not representable in DAMF or the ADM profile: 2 trim configuration sets"]
    );
    assert_eq!(
        t.trim,
        Some(louder),
        "the last set is kept beside the state"
    );
}

/// `global_trim_mode` 0 and 1 carry no configuration, and leave no line.
#[test]
fn trim_modes_without_configurations_leave_no_line() {
    let t = run(&[with_trims(0, Vec::new()), with_trims(1, Vec::new())]);
    assert!(t.losses.is_empty(), "{:?}", kinds(&t.losses));
    assert_eq!(t.trim, None);
}

// ---------------------------------------------------------------------------
// H2: object_div_mode 3

/// What the parser makes today of an update whose `obj_div_block` says
/// `b_object_divergence` 1, `object_div_mode` 3, `object_div_code` 26: the
/// value of table 42 at 26, as for mode 2 (`oadec-emdf/src/oamd.rs`, the
/// `_` arm of the mode match). The structure cannot tell the two apart; this
/// stands in for mode 3 until P1's mark exists.
fn reserved_divergence_mode_as_parsed_today() -> Oamd {
    let mut p = payload();
    p.elements.push(element_md(
        5,
        Element::ExtendedObject(ExtendedObjectElement {
            divergence: Some(vec![vec![0.0], vec![DIVERGENCE_CODE[26]]]),
            ext_precision: None,
        }),
    ));
    p
}

/// TS 103 420 V1.2.1 table 40: `object_div_mode` 3 is reserved. The syntax of
/// clause 5.5.14 reads six bits of `object_div_code` after it, so the bits
/// are consumed as for mode 2, but no value is defined for them: the output
/// drops reserved data, not a divergence. Stop 2 counts the update as
/// `reserved-data-dropped` and not as `divergence-dropped`.
///
/// Red today: the timeline counts one `divergence-dropped` and no reserved
/// data.
#[test]
#[ignore = "r6 durak 2: P1's reserved object_div_mode mark, and mode 3 counted as reserved-data-dropped, not divergence-dropped"]
fn a_reserved_divergence_mode_is_reserved_data_not_a_divergence() {
    let t = run(&[reserved_divergence_mode_as_parsed_today()]);
    assert_eq!(
        entry(&t.losses, "divergence-dropped"),
        None,
        "mode 3 defines no divergence: {:?}",
        kinds(&t.losses)
    );
    assert_eq!(
        entry(&t.losses, "reserved-data-dropped").map(|e| (e.0, e.1)),
        Some((1, LossClass::Unrepresentable)),
        "mode 3 is reserved data: {:?}",
        kinds(&t.losses)
    );
    assert!(!t.losses.declared_loss(), "the exit code stays 0");
}

/// What the stand-in does today, which the red test above is to change: one
/// divergence, at the object, at sample 0. Kept green so that a change of
/// today's behaviour is seen before stop 2 rewrites both tests.
#[test]
fn today_a_reserved_divergence_mode_is_counted_as_a_divergence() {
    let t = run(&[reserved_divergence_mode_as_parsed_today()]);
    assert_eq!(kinds(&t.losses), [("divergence-dropped", 1)]);
    assert_eq!(
        entry(&t.losses, "divergence-dropped").map(|e| e.2),
        Some(vec![(10, 0)])
    );
}

// ---------------------------------------------------------------------------
// Found while taking stock of what the writers write: two bed instances
// that carry the same channel.

/// Two bed instances, each the LFE alone, and one dynamic object. TS 103 420
/// V1.2.1 clauses 5.6.0.9 and 5.6.0.10 allow more than one bed instance and
/// say nothing against a channel in two of them.
fn two_lfe_instances() -> Program {
    Program {
        beds: vec![vec![BedChannel::LFE], vec![BedChannel::LFE]],
        isf_index: None,
        isf_objects: 0,
        dynamic_objects: 1,
    }
}

/// The audio file of a DAMF set of `two_lfe_instances` whose one frame is
/// `row` (first LFE, second LFE, object), and the writer's ledger; `None`
/// when the writer refuses the programme.
fn damf_of_two_lfe_instances(tag: &str, row: [i32; 3]) -> Option<(Vec<u8>, LossLedger)> {
    let dir = std::env::temp_dir().join(format!("oadec-triggers-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let written = DamfWriter::create(
        &dir,
        "d",
        &two_lfe_instances(),
        48_000,
        &DamfOptions::default(),
    )
    .ok()
    .map(|mut w| {
        w.write_frame(&row).unwrap();
        let summary = w.finish().unwrap();
        (
            std::fs::read(dir.join("d.atmos.audio")).unwrap(),
            summary.losses,
        )
    });
    std::fs::remove_dir_all(&dir).ok();
    written
}

/// Today both instances' LFE go to one channel of the set and the second
/// overwrites the first: a set whose first LFE is loud is the same bytes as
/// one whose first LFE is silent, and the ledger is empty. Kept green so that
/// stop 2 sees what it changes.
#[test]
fn today_the_first_of_two_lfe_instances_is_lost_without_a_line() {
    let (loud, ledger) = damf_of_two_lfe_instances("loud", [1000, 0, 0]).expect("written");
    let (silent, _) = damf_of_two_lfe_instances("silent", [0, 0, 0]).expect("written");
    assert!(loud == silent, "the first LFE reached the file");
    assert!(ledger.is_empty(), "{:?}", kinds(&ledger));
}

/// What stop 2 is to decide: a channel of the programme that reaches no
/// channel of the output is refused, or counted. Either passes here; silence
/// does not.
#[test]
#[ignore = "r6 durak 2: a bed channel carried by two instances is refused or counted, not overwritten in silence (needs a decision)"]
fn a_bed_channel_in_two_instances_is_refused_or_counted() {
    match damf_of_two_lfe_instances("decided", [1000, 0, 0]) {
        None => {}
        Some((_, ledger)) => assert!(
            !ledger.is_empty(),
            "the first LFE is overwritten and the ledger says nothing"
        ),
    }
}
