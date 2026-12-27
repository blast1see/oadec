//! Round 6, P3, stop 2: every loss kind made to happen from payload bytes.
//!
//! `ledger_completeness.rs` and `ledger_triggers.rs` build `Oamd` values by
//! hand; here every payload is written by `oadec_synth::oamd` from the syntax
//! of TS 103 420 V1.2.1, read by `Oamd::parse`, and taken through the
//! timeline into a DAMF set and an ADM file, as `oadec decode` does. Each
//! scenario names the clause of the field it sets.
//!
//! Three kinds do not come from a payload field: `event-beyond-end-dropped`
//! (where the programme ends), `out-of-order-written-as-is` (the order the
//! payloads arrive in) and `non-profile-sample-rate` (the rate of the
//! stream). They are made to happen by where the payloads are put and by
//! the rate the outputs are written at, the payloads still being bytes. A
//! stream (TrueHD or E-AC-3) carrying such payloads cannot be made here:
//! `oadec-synth` writes OAMD payload bytes and no EMDF or Evolution frame
//! around them.

mod support;

use std::collections::BTreeSet;

use oadec_spatial::{LossClass, LossKind};
use oadec_synth::oamd::{
    BasicInfo, BlockTiming, Coords, Distance, Divergence, ElementBody, ElementMd,
    ExtendedObjectElement, GainCode, InfoBlock, Position, PriorityCode, RawBits, RenderInfo,
    SampleOffset, Screen, Size, SizedBlock, TrimConfig, TrimElement, Zone,
};
use support::{
    Ledgers, Outputs, block, count, kinds, lfe_and_object, mixed, objects, outputs, run,
};

/// Which output a kind is counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Both,
    Damf,
    Adm,
}

/// A payload whose dynamic object is moved to `x`, which makes its update
/// an event.
fn moved(x: u8) -> oadec_synth::oamd::Payload {
    let mut p = lfe_and_object();
    block(&mut p, 1, 0).render.position = Some(Position {
        coords: Coords::Absolute {
            x,
            y: 31,
            z_positive: true,
            z: 0,
        },
        distance: None,
    });
    p
}

fn with_element(
    mut p: oadec_synth::oamd::Payload,
    body: ElementBody,
) -> oadec_synth::oamd::Payload {
    p.elements.push(ElementMd::new(body));
    p
}

fn trim(warp_mode: u8, global_trim_mode: u8) -> TrimElement {
    TrimElement {
        warp_mode,
        reserved: 0,
        global_trim_mode,
        configs: if global_trim_mode == 2 {
            vec![TrimConfig::Default; 9]
        } else {
            Vec::new()
        },
        disable_per_object: None,
    }
}

fn extended(object: Vec<Divergence>) -> ElementBody {
    ElementBody::Extended(ExtendedObjectElement {
        divergence: Some(vec![vec![Divergence::NotCoded; object.len()], object]),
        ext_precision: None,
    })
}

/// The scenario that makes `kind` happen, its ledgers, and where it is
/// counted.
fn scenario(kind: LossKind) -> (Ledgers, Target) {
    let tag = kind.name();
    let p = lfe_and_object;
    match kind {
        // Table 24: a 1536-sample ramp; profile table 11 writes 250 after the
        // first block.
        LossKind::RampReplaced => (support::plain(tag, &[moved(10), moved(40)]), Target::Adm),
        // Clause 5.5.10, `object_priority_bits` 16: priority 0.5.
        LossKind::ImportanceOmitted => {
            let mut q = p();
            block(&mut q, 1, 0).basic.priority = Some(PriorityCode::Bits(16));
            (support::plain(tag, &[q]), Target::Adm)
        }
        // A bed gain that changes after the first payload (Table 18/19).
        LossKind::BedEventDropped => {
            let mut q = p();
            block(&mut q, 0, 0).basic.gain = Some(GainCode::Bits(20));
            (support::plain(tag, &[p(), q]), Target::Adm)
        }
        // A first bed state at a gain other than 0 dB.
        LossKind::BedGainDropped => {
            let mut q = p();
            block(&mut q, 0, 0).basic.gain = Some(GainCode::Bits(20));
            (support::plain(tag, &[q]), Target::Adm)
        }
        // Clause 5.6.1.1.18, `b_object_use_screen_ref`.
        LossKind::ScreenReferenceDropped => {
            let mut q = p();
            block(&mut q, 1, 0).render.screen = Some(Screen::Screen {
                factor: 3,
                depth: 1,
            });
            (support::plain(tag, &[q]), Target::Adm)
        }
        // Clause 5.5.12, `b_disable_trim_per_obj` and the object's
        // `b_disable_trim`.
        LossKind::TrimBypassDropped => {
            let mut t = trim(1, 0);
            t.disable_per_object = Some(vec![false, true]);
            (
                support::plain(tag, &[with_element(p(), ElementBody::Trim(t))]),
                Target::Adm,
            )
        }
        // Clause 5.6.1.1.15 to 17: a distance factor.
        LossKind::DistanceDropped => {
            let mut q = p();
            if let Some(pos) = &mut block(&mut q, 1, 0).render.position {
                pos.distance = Some(Distance::Factor(3));
            }
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.5.14, mode 2 and `object_div_code` 26 (Table 42).
        LossKind::DivergenceDropped => (
            support::plain(
                tag,
                &[with_element(p(), extended(vec![Divergence::Code(26)]))],
            ),
            Target::Both,
        ),
        // Clause 5.6.5.2, `global_trim_mode` 2.
        LossKind::TrimConfigDropped => (
            support::plain(tag, &[with_element(p(), ElementBody::Trim(trim(1, 2)))]),
            Target::Both,
        ),
        // Clause 5.6.4.10, `b_additional_table_data_exists`.
        LossKind::AdditionalTableDataDropped => {
            let mut q = p();
            block(&mut q, 1, 0).additional = Some(SizedBlock {
                data: RawBits::bytes(&[0xA5]),
                size: None,
            });
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.0.3 and Table 27: a second object element, alternate set 1.
        LossKind::AlternateObjectDataDropped => {
            let mut q = p();
            q.alternate_object_data_present = true;
            let mut second = q.elements[0].clone();
            second.alternate_id = 1;
            q.elements.push(second);
            (support::plain(tag, &[q]), Target::Both)
        }
        // Table 26: id 3 is reserved.
        LossKind::UnknownElementDropped => {
            let mut e = ElementMd::new(ElementBody::Raw(RawBits::bytes(&[0x80])));
            e.id = 3;
            let mut q = p();
            q.elements.push(e);
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.0.8.
        LossKind::BedDistributeDropped => {
            let mut q = p();
            mixed(&mut q).bed_chan_distribute = true;
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.4.1: `content_description[0]` and `reserved_data()`.
        LossKind::ReservedDataDropped => {
            let mut q = p();
            let m = mixed(&mut q);
            m.content_description |= 0b0001;
            m.reserved = SizedBlock {
                data: RawBits::bytes(&[0x12]),
                size: None,
            };
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.5.1: LoRo, where the outputs read warping.
        LossKind::WarpModeDropped => (
            support::plain(tag, &[with_element(p(), ElementBody::Trim(trim(3, 0)))]),
            Target::Both,
        ),
        // Clause 5.6.1.2, `object_size_idx` 2 with three different axes.
        LossKind::SizeAxesCollapsed => {
            let mut q = p();
            block(&mut q, 1, 0).render.size = Some(Size::Separate {
                width: 4,
                depth: 8,
                height: 12,
            });
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.2.3: a sample offset of 16 puts the first event after 0.
        LossKind::LateFirstEventHeld => {
            let mut q = p();
            objects(&mut q).timing.sample_offset = SampleOffset::Bits(16);
            (support::plain(tag, &[q]), Target::Adm)
        }
        // Clause 5.5.7: two blocks of one payload at the same offset.
        LossKind::SamePositionSuperseded => {
            let mut q = moved(10);
            let o = objects(&mut q);
            o.timing.blocks.push(BlockTiming {
                offset_factor: 0,
                ramp: support::RAMP_1536,
            });
            o.objects[0].push(InfoBlock {
                basic_status: 0,
                ..InfoBlock::bed(BasicInfo::UNITY)
            });
            let mut far = InfoBlock::full(BasicInfo::UNITY, RenderInfo::CENTRE);
            far.render.position = Some(Position {
                coords: Coords::Absolute {
                    x: 50,
                    y: 31,
                    z_positive: true,
                    z: 0,
                },
                distance: None,
            });
            o.objects[1].push(far);
            (support::plain(tag, &[q]), Target::Adm)
        }
        // A payload at sample 9216, past the 6144 frames written.
        LossKind::EventBeyondEndDropped => (
            outputs(tag, &[(p(), 0), (moved(40), 9216)], &Outputs::default()),
            Target::Both,
        ),
        // Table 20: zone index 6 is reserved.
        LossKind::ReservedZoneReadAsAll => {
            let mut q = p();
            block(&mut q, 1, 0).render.zone = Some(Zone {
                idx: 6,
                elevation: true,
            });
            (support::plain(tag, &[q]), Target::Both)
        }
        // Clause 5.6.0.11: ISF SR3.1.0.0 (four objects), `--isf drop`.
        LossKind::IsfDropped => {
            let mut q = p();
            mixed(&mut q).content_description |= 0b0100;
            q.object_count = 6;
            let o = objects(&mut q);
            for _ in 0..4 {
                o.objects.insert(1, vec![InfoBlock::bed(BasicInfo::UNITY)]);
            }
            (
                outputs(
                    tag,
                    &[(q, 0)],
                    &Outputs {
                        isf_drop: true,
                        ..Outputs::default()
                    },
                ),
                Target::Both,
            )
        }
        // An object's event at 1536 after one at 3072: the second payload is
        // put before the first.
        LossKind::OutOfOrderWrittenAsIs => (
            outputs(
                tag,
                &[(moved(10), 3072), (moved(40), 1536)],
                &Outputs::default(),
            ),
            Target::Damf,
        ),
        // The outputs written at 44 100 Hz, `--adm-allow-non-profile-rate`.
        LossKind::NonProfileSampleRate => (
            outputs(
                tag,
                &[(p(), 0)],
                &Outputs {
                    rate: 44_100,
                    allow_non_profile_rate: true,
                    ..Outputs::default()
                },
            ),
            Target::Adm,
        ),
        LossKind::RenderObjectSize
        | LossKind::RenderObjectZones
        | LossKind::RenderObjectElevation
        | LossKind::RenderObjectSnap
        | LossKind::RenderBedDistributionLayout
        | LossKind::RenderBedDistributionUnmeasured => {
            panic!("render-only kind in the file format schema: {kind:?}")
        }
    }
}

/// Every kind of `LossKind::ALL` comes out of payload bytes, in the output it
/// belongs to and in no other where it belongs to one; and the exit code
/// follows the class.
#[test]
fn every_kind_is_made_to_happen_from_payload_bytes() {
    let mut seen = BTreeSet::new();
    for kind in LossKind::ALL {
        let (ledgers, target) = scenario(kind);
        let name = kind.name();
        let (damf, adm) = (count(&ledgers.damf, name), count(&ledgers.adm, name));
        let where_ = format!(
            "{name}: damf {:?}, adm {:?}",
            kinds(&ledgers.damf),
            kinds(&ledgers.adm)
        );
        match target {
            Target::Both => assert!(damf > 0 && adm > 0, "{where_}"),
            Target::Damf => assert!(damf > 0 && adm == 0, "{where_}"),
            Target::Adm => assert!(adm > 0 && damf == 0, "{where_}"),
        }
        let declared = kind.class() == LossClass::DeclaredLoss;
        let ledger = if target == Target::Damf {
            &ledgers.damf
        } else {
            &ledgers.adm
        };
        assert_eq!(ledger.declared_loss(), declared, "{where_}");
        seen.insert(kind);
    }
    assert_eq!(seen.len(), LossKind::ALL.len());
}

/// The plain payload leaves no line in either output: the scenarios above owe
/// their lines to the field each sets.
#[test]
fn the_plain_payload_loses_nothing() {
    let l = support::plain("plain", &[lfe_and_object()]);
    assert!(l.damf.is_empty(), "{:?}", kinds(&l.damf));
    assert!(l.adm.is_empty(), "{:?}", kinds(&l.adm));
}

/// `oa_md_version_bits` other than 0 (clause 5.6.0.1) and the two reserved
/// bits of the trim element (clause 5.5.12) are reserved data, each a source of
/// its own, once per change; a payload without a trim element leaves the
/// second as it was.
#[test]
fn another_version_and_the_reserved_trim_bits_are_counted_once_per_change() {
    let version = |v| oadec_synth::oamd::Payload {
        version: v,
        ..lfe_and_object()
    };
    let t = run(&[version(0), version(1), version(1), version(4), version(0)]);
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 2)]);
    assert_eq!(
        t.losses.examples(LossKind::ReservedDataDropped),
        [(0, 1536), (0, 4608)]
    );
    let bits = |reserved| {
        let mut p = lfe_and_object();
        p.elements
            .push(ElementMd::new(ElementBody::Trim(TrimElement {
                warp_mode: 1,
                reserved,
                global_trim_mode: 0,
                configs: Vec::new(),
                disable_per_object: None,
            })));
        p
    };
    let none = lfe_and_object();
    let t = run(&[bits(0), bits(1), none, bits(1), bits(2), bits(0), bits(2)]);
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 3)]);
    assert_eq!(
        t.losses.examples(LossKind::ReservedDataDropped),
        [(0, 1536), (0, 6144), (0, 9216)]
    );
}

// ---------------------------------------------------------------------------
// Extended-object elements the parser keeps unread (round 6, H3 and H5b).

/// An extended-object element after a second object element is the
/// extended data of that alternate set; the parser keeps it unread (id 5,
/// as bytes), and the ledger counts alternate object data, not an element
/// without a syntax.
#[test]
fn an_extended_element_after_a_second_object_element_is_alternate_data() {
    let mut q = lfe_and_object();
    q.alternate_object_data_present = true;
    let mut second = q.elements[0].clone();
    second.alternate_id = 1;
    q.elements.push(second);
    let mut ext = ElementMd::new(extended(vec![Divergence::Code(26)]));
    ext.alternate_id = 1;
    q.elements.push(ext);
    let oamd = support::parsed(&q);
    assert!(
        matches!(
            oamd.elements[2].element,
            oadec_emdf::oamd::Element::Unknown(_)
        ) && oamd.elements[2].id == 5,
        "the parser keeps it unread: {:?}",
        oamd.elements[2]
    );
    let t = support::run(&[q]);
    assert_eq!(
        kinds(&t.losses),
        [("alternate-object-data-dropped", 1)],
        "and no divergence: the element is not read"
    );
}

/// An extended-object element before any object element has nothing to be
/// read against; it is counted as an element the timeline cannot read.
#[test]
fn an_extended_element_before_the_object_element_is_unread() {
    let mut q = lfe_and_object();
    q.elements
        .insert(0, ElementMd::new(extended(vec![Divergence::Code(26)])));
    let oamd = support::parsed(&q);
    assert!(
        matches!(
            oamd.elements[0].element,
            oadec_emdf::oamd::Element::Unknown(_)
        ) && oamd.elements[0].id == 5,
        "{:?}",
        oamd.elements[0]
    );
    let t = support::run(&[q]);
    assert_eq!(kinds(&t.losses), [("unknown-element-dropped", 1)]);
}

/// The object element's five reserved bits (clause 5.5.5) are reserved data
/// too, from bytes as from structures.
#[test]
fn the_reserved_bits_of_the_object_element_are_reserved_data() {
    let mut q = lfe_and_object();
    objects(&mut q).reserved = Some(0b10101);
    let t = support::run(&[q]);
    assert_eq!(kinds(&t.losses), [("reserved-data-dropped", 1)]);
}
