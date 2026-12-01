//! Round 6, P3: the loss kinds no test made happen, the reserved codes the
//! parser reads on past, and two bed instances of one channel.
//!
//! Stop 1 found every kind but `trim-config-dropped` made to happen by some
//! test built from structures; the first tests below make it happen.
//!
//! TS 103 420 V1.2.1 table 40 reserves `object_div_mode` 3 and table 17
//! `object_size_idx` 3. Since round 6 the parser reads on past both, applies
//! no value and marks the update (`ExtendedObjectElement::reserved_divergence`,
//! `RenderInfo::size_reserved`); the ledger counts them as reserved data,
//! payload-wide, once per change, as it counts the rest of the reserved data.
//! A divergence of mode 0 to 2 is still a divergence.
//!
//! A bed channel that two bed instances carry has one element id and one
//! output channel; the writers used to let the second instance overwrite the
//! first without a line. They refuse such a programme now.

mod support;

use oadec_emdf::oamd::{
    BasicInfo, Bed, BedChannel, BlockTiming, Element, ElementMd, ExtendedObjectElement, Gain, Oamd,
    ObjectElement, ObjectInfoBlock, ProgramAssignment, RenderInfo, ReservedDivergence, Status,
    TrimConfig, TrimElement, UpdateTiming,
};
use oadec_spatial::{
    AdmError, AdmOptions, AdmWriter, DamfError, DamfOptions, DamfWriter, LossClass, LossLedger,
    Program, Timeline,
};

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
        reserved: 0,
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
// H2: object_div_mode 3, and object_size_idx 3

/// One update of the dynamic object whose divergence the parser marked as
/// coded with the reserved `object_div_mode` 3: its value reads as 0 and the
/// mark names the object and the block (P1's `reserved_divergence`).
fn marked_reserved_divergence(block: usize) -> Oamd {
    let mut p = payload();
    p.elements.push(element_md(
        5,
        Element::ExtendedObject(ExtendedObjectElement {
            divergence: Some(vec![vec![0.0], vec![0.0]]),
            ext_precision: None,
            reserved_divergence: vec![ReservedDivergence {
                object: 1,
                block,
                code: 26,
            }],
            reserved_divergence_codes: Vec::new(),
        }),
    ));
    p
}

/// TS 103 420 V1.2.1 table 40: `object_div_mode` 3 is reserved. The parser
/// reads the six `object_div_code` bits clause 5.5.14 puts after it, applies
/// no value and marks the block; the ledger counts reserved data, once per
/// change of the marked (object, block) pairs, payload-wide (element 0, the
/// first sample of the payload), and no divergence.
#[test]
fn a_reserved_divergence_mode_is_reserved_data_not_a_divergence() {
    let mut other_block = marked_reserved_divergence(0);
    // the same mark on another block of a payload of two blocks
    {
        let Element::Object(o) = &mut other_block.elements[0].element else {
            unreachable!()
        };
        o.timing.blocks.push(BlockTiming {
            block_offset_factor: 8,
            ramp_duration: 1536,
        });
        for updates in &mut o.objects {
            let again = updates[0].clone();
            updates.push(again);
        }
        let Element::ExtendedObject(x) = &mut other_block.elements[1].element else {
            unreachable!()
        };
        x.divergence = Some(vec![vec![0.0, 0.0], vec![0.0, 0.0]]);
        x.reserved_divergence[0].block = 1;
    }
    // 0: counted; 1536: the same pair, restated; 3072: another pair
    let t = run(&[
        marked_reserved_divergence(0),
        marked_reserved_divergence(0),
        other_block,
    ]);
    assert_eq!(
        entry(&t.losses, "reserved-data-dropped"),
        Some((2, LossClass::Unrepresentable, vec![(0, 0), (0, 3072)])),
        "{:?}",
        kinds(&t.losses)
    );
    assert_eq!(entry(&t.losses, "divergence-dropped"), None);
    assert!(!t.losses.declared_loss(), "the exit code stays 0");
}

/// A divergence of mode 0 to 2 is still a divergence (and no reserved data).
#[test]
fn a_coded_divergence_is_still_a_divergence() {
    let mut p = payload();
    p.elements.push(element_md(
        5,
        Element::ExtendedObject(ExtendedObjectElement {
            divergence: Some(vec![vec![0.0], vec![0.5]]),
            ext_precision: None,
            ..Default::default()
        }),
    ));
    let t = run(&[p]);
    assert_eq!(kinds(&t.losses), [("divergence-dropped", 1)]);
}

/// Table 17: `object_size_idx` 3 is reserved. The parser reads on, gives the
/// update size 0 and marks it (`size_reserved`); the ledger counts reserved
/// data as for the divergence mode: payload-wide, once per change of the
/// marked pairs.
#[test]
fn a_reserved_size_index_is_reserved_data() {
    let mut marked = payload();
    {
        let Element::Object(o) = &mut marked.elements[0].element else {
            unreachable!()
        };
        o.objects[1][0].render.size_reserved = true;
    }
    let t = run(&[marked.clone(), marked, payload()]);
    assert_eq!(
        entry(&t.losses, "reserved-data-dropped"),
        Some((1, LossClass::Unrepresentable, vec![(0, 0)])),
        "{:?}",
        kinds(&t.losses)
    );
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 1)]);
}

/// The payload bytes of the two reserved codes, written by the payload
/// writer from the syntax and read by the parser: the same lines.
#[test]
fn reserved_codes_in_payload_bytes_are_reserved_data() {
    use oadec_synth::oamd::{Divergence, ElementBody, ElementMd, ExtendedObjectElement, Size};
    let mode = |d: Divergence| {
        let mut p = support::lfe_and_object();
        p.elements.push(ElementMd::new(ElementBody::Extended(
            ExtendedObjectElement {
                divergence: Some(vec![vec![Divergence::NotCoded], vec![d]]),
                ext_precision: None,
            },
        )));
        p
    };
    let three = support::run(&[mode(Divergence::Reserved(26))]);
    assert_eq!(
        support::kinds(&three.losses),
        [("reserved-data-dropped", 1)]
    );
    let two = support::run(&[mode(Divergence::Code(26))]);
    assert_eq!(support::kinds(&two.losses), [("divergence-dropped", 1)]);

    let mut size = support::lfe_and_object();
    support::block(&mut size, 1, 0).render.size = Some(Size::Reserved);
    let t = support::run(&[size]);
    assert_eq!(support::kinds(&t.losses), [("reserved-data-dropped", 1)]);
}

// ---------------------------------------------------------------------------
// Two bed instances that carry the same channel (found in stop 1, E1).

/// Two bed instances, each the LFE alone, and one dynamic object. TS 103 420
/// V1.2.1 clauses 5.6.0.9 and 5.6.0.10 allow more than one bed instance and
/// say nothing against a channel in two of them; an output has one channel
/// for it, so the writers refuse the programme before they write a byte.
fn two_lfe_instances() -> Program {
    Program {
        beds: vec![vec![BedChannel::LFE], vec![BedChannel::LFE]],
        isf_index: None,
        isf_objects: 0,
        dynamic_objects: 1,
    }
}

fn temp(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-triggers-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Files in `dir`.
fn files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn a_bed_channel_in_two_instances_is_refused_by_the_damf_writer() {
    let dir = temp("damf-two-lfe");
    let refused = DamfWriter::create(
        &dir,
        "d",
        &two_lfe_instances(),
        48_000,
        &DamfOptions::default(),
    );
    let written = files(&dir);
    std::fs::remove_dir_all(&dir).ok();
    let Err(e) = refused else {
        panic!("the set was created")
    };
    assert!(
        matches!(e, DamfError::RepeatedBedChannel(BedChannel::LFE)),
        "{e:?}"
    );
    assert_eq!(
        e.to_string(),
        "bed channel LFE is carried by more than one bed instance, and a Dolby Atmos master file has one channel for it"
    );
    assert_eq!(written, 0, "no file is written");
}

#[test]
fn a_bed_channel_in_two_instances_is_refused_by_the_adm_writer() {
    let dir = temp("adm-two-lfe");
    let refused = AdmWriter::create(
        &dir.join("a.wav"),
        &two_lfe_instances(),
        48_000,
        &AdmOptions::default(),
    );
    let written = files(&dir);
    std::fs::remove_dir_all(&dir).ok();
    let Err(e) = refused else {
        panic!("the file was created")
    };
    assert!(
        matches!(e, AdmError::RepeatedBedChannel(BedChannel::LFE)),
        "{e:?}"
    );
    assert_eq!(
        e.to_string(),
        "bed channel LFE is carried by more than one bed instance, and a Dolby Atmos master ADM bed has one track for it"
    );
    assert_eq!(written, 0, "no file is written");
}

/// One bed instance, and two bed instances of different channels, are
/// written as before by both writers.
#[test]
fn bed_instances_of_different_channels_are_written() {
    for (tag, beds) in [
        (
            "one",
            vec![vec![BedChannel::L, BedChannel::R, BedChannel::LFE]],
        ),
        (
            "two",
            vec![vec![BedChannel::L, BedChannel::R], vec![BedChannel::LFE]],
        ),
    ] {
        let program = Program {
            beds,
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        assert_eq!(program.repeated_bed_channel(), None);
        let dir = temp(&format!("beds-{tag}"));
        let damf = DamfWriter::create(&dir, "d", &program, 48_000, &DamfOptions::default());
        let adm = AdmWriter::create(&dir.join("a.wav"), &program, 48_000, &AdmOptions::default());
        let ok = (damf.is_ok(), adm.is_ok());
        drop((damf, adm));
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(ok, (true, true), "{tag}");
    }
}

/// Built from payload bytes: a programme assignment of two bed instances
/// that both carry the LFE parses, and is refused by both writers.
#[test]
fn two_lfe_instances_from_payload_bytes_are_refused() {
    use oadec_synth::oamd::{BasicInfo, Bed as SynthBed, InfoBlock};
    let mut p = support::lfe_and_object();
    support::mixed(&mut p).beds = vec![SynthBed::LfeOnly, SynthBed::LfeOnly];
    p.object_count = 3;
    support::objects(&mut p)
        .objects
        .insert(0, vec![InfoBlock::bed(BasicInfo::UNITY)]);
    let program = Program::from_oamd(&support::parsed(&p));
    assert_eq!(program.repeated_bed_channel(), Some(BedChannel::LFE));
    let dir = temp("bytes-two-lfe");
    let damf = DamfWriter::create(&dir, "d", &program, 48_000, &DamfOptions::default());
    let adm = AdmWriter::create(&dir.join("a.wav"), &program, 48_000, &AdmOptions::default());
    let written = files(&dir);
    std::fs::remove_dir_all(&dir).ok();
    assert!(matches!(damf, Err(DamfError::RepeatedBedChannel(_))));
    assert!(matches!(adm, Err(AdmError::RepeatedBedChannel(_))));
    assert_eq!(written, 0);
}
