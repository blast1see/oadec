//! Object Audio Metadata of an E-AC-3 stream (round 19, P13): events past the
//! end of a set without audio, a payload the timeline refuses, and a position
//! code the standard does not define.
//!
//! The payloads are written by `oadec_synth::oamd` and put into the frames of
//! an authored stream beside its own JOC payloads; what is expected comes from
//! where they were put, never from the decode under test.

mod support;

use std::path::PathBuf;

use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_engine::api::{self, ObjectOptions, Source, VerifyOptions, verify};
use oadec_engine::eac3_objects::DECODER_DELAY;
use oadec_synth::oamd::{
    BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload,
    Position, Program, Ramp, RenderInfo, SampleOffset, Timing, TrimElement,
};
use support::carrier;

const SCENE: &str = "../oadec-cli/tests/fixtures/authored-scene.ec3";
/// Samples in a frame.
const FRAME: u64 = 1536;
/// Frames of the streams here.
const FRAMES: usize = 6;
/// The elements of the authored scene: the LFE and 15 objects.
const ELEMENTS: usize = 16;

/// A payload of the scene's programme whose first object goes to `x`, at
/// `offset` samples past its frame.
fn payload(x: u8, offset: u64) -> Payload {
    let mut objects = vec![vec![InfoBlock::inactive()]; ELEMENTS];
    objects[0] = vec![InfoBlock::bed(BasicInfo::UNITY)];
    objects[1] = vec![InfoBlock::full(
        BasicInfo::UNITY,
        RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x,
                    y: 31,
                    z_positive: true,
                    z: 0,
                },
                distance: None,
            }),
            ..RenderInfo::CENTRE
        },
    )];
    Payload {
        program: Program::DynamicOnly { lfe_present: true },
        elements: vec![ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Bits((offset % 32) as u8),
                blocks: vec![BlockTiming {
                    offset_factor: (offset / 32) as u8,
                    ramp: Ramp::Code(1),
                }],
            },
            reserved: None,
            objects,
        }))],
        ..Payload::dynamic(ELEMENTS)
    }
}

/// The first frames of the scene, each with its own JOC payload and the
/// metadata given for it.
fn stream(of: impl Fn(usize) -> Payload) -> Vec<u8> {
    let scene = carrier::fixture(SCENE);
    let end = carrier::groups(&scene).unwrap()[FRAMES][0].0;
    let scene = &scene[..end];
    let joc = carrier::first_payloads(scene, PAYLOAD_ID_JOC);
    carrier::with_containers(scene, |g| {
        let oamd = of(g).write().unwrap();
        let joc = joc[g].as_deref().expect("a JOC payload in every frame");
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &oamd),
            (PAYLOAD_ID_JOC, joc),
        ]))
    })
    .unwrap()
}

struct Set {
    /// Its files have the names of a partial output.
    partial: bool,
    metadata: String,
    said: String,
}

impl Set {
    /// The events of the first object: the sample of each.
    fn samples(&self) -> Vec<u64> {
        self.metadata
            .split("  - ID: ")
            .filter_map(|e| e.strip_prefix("10\n    samplePos: "))
            .map(|e| e.lines().next().unwrap().parse().unwrap())
            .collect()
    }

    /// The lines that say events past the end were dropped.
    fn dropped(&self) -> Vec<&str> {
        self.said
            .lines()
            .filter(|l| l.contains("at or after the programme end"))
            .collect()
    }
}

fn damf(tag: &str, bytes: &[u8], metadata_only: bool) -> Set {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("oadec-r19-end-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut said = Vec::new();
    let objects = api::decode_objects(
        &Source::memory(tag, bytes.to_vec()),
        &dir.join("set"),
        &ObjectOptions {
            metadata_only,
            ..ObjectOptions::default()
        },
        &mut said,
    )
    .unwrap_or_else(|e| panic!("{tag}: {e:#}"));
    objects.print_summary(&mut said).unwrap();
    objects.findings().unwrap().report(&mut said).unwrap();
    let partial = dir.join("set.partial.atmos.metadata");
    let whole = dir.join("set.atmos.metadata");
    let set = Set {
        partial: partial.exists() && !whole.exists(),
        metadata: std::fs::read_to_string(if partial.exists() { partial } else { whole }).unwrap(),
        said: String::from_utf8(said).unwrap(),
    };
    std::fs::remove_dir_all(&dir).unwrap();
    set
}

/// The output ends the delay of the decoder before the frames do, so an event
/// late in the last frame is at or after its end. A set without audio leaves
/// it out and counts it as the set with audio does.
#[test]
fn metadata_only_drops_the_events_past_the_end_of_the_objects() {
    let last = FRAME * (FRAMES as u64 - 1);
    let end = FRAME * FRAMES as u64 - DECODER_DELAY as u64;
    for (at, written) in [(end - 1, true), (end, false), (end + 40, false)] {
        let bytes = stream(|g| payload(10 + g as u8, if g + 1 == FRAMES { at - last } else { 0 }));
        let [full, only] =
            [false, true].map(|only| damf(&format!("late-{at}-{only}"), &bytes, only));
        let mut expected: Vec<u64> = (0..FRAMES as u64 - 1).map(|g| g * FRAME).collect();
        expected.extend(written.then_some(at));
        for (set, name) in [(&full, "with audio"), (&only, "without")] {
            assert_eq!(set.samples(), expected, "{at} {name}");
            assert_eq!(set.dropped().len(), usize::from(!written), "{}", set.said);
        }
        assert_eq!(only.metadata, full.metadata, "{at}");
        assert_eq!(only.dropped(), full.dropped(), "{at}");
    }
}

/// A payload of another programme ends an output of one: with audio and
/// without, both are partial, end at the same sample and say why.
#[test]
fn a_payload_of_another_programme_ends_the_output() {
    let bytes = stream(|g| {
        let mut p = payload(10 + g as u8, 0);
        if g == 3 {
            p.program = Program::DynamicOnly { lfe_present: false };
            let ElementBody::Object(element) = &mut p.elements[0].body else {
                unreachable!("the one element is of objects");
            };
            element.objects[0] = vec![InfoBlock::inactive()];
        }
        p
    });
    let [full, only] = [false, true].map(|only| damf(&format!("programme-{only}"), &bytes, only));
    for set in [&full, &only] {
        let says = |text: &str| assert!(set.said.contains(text), "{}", set.said);
        assert!(set.partial, "{}", set.said);
        says(
            "stopped at frame group 3: the object programme changed from 1 bed channels and 15 \
             objects to 0 bed channels and 16 objects, which one output cannot follow; 4352 \
             samples written",
        );
        says("mid-stream configuration change (the object programme); the output ends there");
        assert_eq!(set.samples(), [0, FRAME, 2 * FRAME]);
    }
    assert_eq!(full.metadata, only.metadata);
}

/// A payload without an object element gives the timeline nothing: it is
/// counted as a problem and named, the frame and why, and the output goes on.
#[test]
fn a_payload_the_timeline_refuses_is_the_first_problem_said() {
    let bytes = stream(|g| {
        let mut p = payload(10 + g as u8, 0);
        if g == 3 {
            p.elements = vec![ElementMd::new(ElementBody::Trim(TrimElement {
                warp_mode: 1,
                reserved: 0,
                global_trim_mode: 0,
                configs: Vec::new(),
                disable_per_object: None,
            }))];
        }
        p
    });
    let [full, only] = [false, true].map(|only| damf(&format!("refused-{only}"), &bytes, only));
    for set in [&full, &only] {
        let says = |text: &str| assert!(set.said.contains(text), "{}", set.said);
        says("1 metadata payload errors");
        says("first problem: frame 3: OAMD payload: payload without an object element");
        assert!(!set.partial, "{}", set.said);
        assert_eq!(set.samples(), [0, 1, 2, 4, 5].map(|g| g * FRAME));
    }
    assert_eq!(full.metadata, only.metadata);
}

/// Code 63 of a position is past the last value the standard gives, and a
/// stream that codes it is told of it by what it is.
#[test]
fn a_position_past_the_wall_is_named_among_the_reserved_values() {
    let said = |x: u8| {
        let bytes = stream(|g| payload(if g == 2 { x } else { 10 }, 0));
        let report = verify(&Source::memory("wall", bytes), &VerifyOptions::default()).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        report.print(false, &mut out, &mut err).unwrap();
        out.append(&mut err);
        String::from_utf8(out).unwrap()
    };
    let text = "1 updates of position code 63, read as the wall";
    assert!(said(63).contains(text), "{}", said(63));
    assert!(!said(62).contains("position code 63"), "{}", said(62));
}
