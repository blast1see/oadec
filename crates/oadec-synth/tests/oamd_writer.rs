//! The OAMD writer against payloads worked out by hand from ETSI TS 103 420
//! V1.2.1 clause 5.5, and against what the syntax forbids.

use oadec_synth::oamd::vectors::VECTORS;
use oadec_synth::oamd::{
    BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, ElementSize, InfoBlock, ObjectElement,
    Payload, Position, Ramp, RawBits, RenderInfo, SampleOffset, Timing,
};

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn every_known_answer_vector_is_written_byte_for_byte() {
    let mut wrong = Vec::new();
    for v in VECTORS {
        match (v.payload)().write() {
            Ok(bytes) if bytes == v.bytes => {}
            Ok(bytes) => wrong.push(format!(
                "{} ({}):\n  by hand {}\n  written {}",
                v.name,
                v.what,
                hex(v.bytes),
                hex(&bytes)
            )),
            Err(e) => wrong.push(format!("{}: refused: {e}", v.name)),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn there_are_at_least_eight_vectors_with_distinct_names() {
    assert!(VECTORS.len() >= 8);
    let mut names: Vec<_> = VECTORS.iter().map(|v| v.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), VECTORS.len());
}

fn one_object(blocks: Vec<InfoBlock>) -> Payload {
    let n = blocks.len();
    let o = ObjectElement {
        timing: Timing {
            sample_offset: SampleOffset::Zero,
            blocks: vec![
                BlockTiming {
                    offset_factor: 0,
                    ramp: Ramp::Code(0),
                };
                n
            ],
        },
        reserved: None,
        objects: vec![blocks],
    };
    Payload {
        elements: vec![ElementMd::new(ElementBody::Object(o))],
        ..Payload::dynamic(1)
    }
}

#[test]
fn what_the_syntax_cannot_carry_is_refused() {
    let full = InfoBlock::full(BasicInfo::UNITY, RenderInfo::CENTRE);
    // Block 0 of an active object implies status 1; 3 cannot be written there.
    let mixed_first = InfoBlock {
        basic_status: 3,
        ..full.clone()
    };
    assert!(one_object(vec![mixed_first]).write().is_err());
    // A differential position in block 0.
    let diff = RenderInfo {
        position: Some(Position {
            coords: Coords::Differential {
                dx: 0,
                dy: 0,
                dz: 0,
            },
            distance: None,
        }),
        ..RenderInfo::CENTRE
    };
    assert!(
        one_object(vec![InfoBlock::full(BasicInfo::UNITY, diff)])
            .write()
            .is_err()
    );
    // A full update with a field absent.
    let partial = InfoBlock::full(
        BasicInfo {
            gain: None,
            ..BasicInfo::UNITY
        },
        RenderInfo::CENTRE,
    );
    assert!(one_object(vec![partial]).write().is_err());
    // Nine blocks.
    assert!(one_object(vec![full.clone(); 9]).write().is_err());
    // An element smaller than its body.
    let mut p = one_object(vec![full]);
    p.elements[0].size = ElementSize::Bytes(1);
    assert!(p.write().is_err());
    // An object count the object element does not have.
    p.object_count = 2;
    p.elements[0].size = ElementSize::Minimal;
    assert!(p.write().is_err());
}

#[test]
fn an_element_may_be_given_more_bytes_than_it_needs() {
    let raw = ElementMd {
        size: ElementSize::Bytes(5),
        ..ElementMd::new(ElementBody::Raw(RawBits::value(3, 0b111)))
    };
    let p = Payload {
        elements: vec![raw],
        ..Payload::dynamic(1)
    };
    let bytes = p.write().unwrap();
    // 14 header bits, 4 id bits, 5 size bits, 40 bits of element, 1 padding.
    assert_eq!(bytes.len(), 8);
}
