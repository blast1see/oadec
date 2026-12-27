//! The events a DAMF set and an ADM file are written of, where an update is no
//! event of theirs (round 19, P13): one that says again what the output holds,
//! and one whose change has no field.

mod support;

use oadec_emdf::oamd::Oamd;
use oadec_spatial::damf::DamfSummary;
use oadec_spatial::{
    AdmOptions, AdmSummary, AdmWriter, DamfOptions, DamfWriter, LossKind, Program, Timeline,
};
use oadec_synth::oamd::{Coords, Payload, Position, Ramp, Size};
use support::{block, lfe_and_object, objects, parsed};

/// The LFE and the object at `x`, with `ramp` at offset 0.
fn at(x: u8, ramp: Ramp) -> Payload {
    let mut p = lfe_and_object();
    objects(&mut p).timing.blocks[0].ramp = ramp;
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

const RAMP: Ramp = Ramp::Code(2);
const AT_ONCE: Ramp = Ramp::Code(0);

struct Written {
    damf: DamfSummary,
    /// The events of the metadata file, each with its `- ID:` line first.
    events: Vec<String>,
    adm: AdmSummary,
    axml: String,
}

impl Written {
    /// The `samplePos` of every event of the element, in file order.
    fn positions(&self, id: u32) -> Vec<u64> {
        let head = format!("{id}\n    samplePos: ");
        self.events
            .iter()
            .filter_map(|e| e.strip_prefix(&head))
            .map(|e| e.lines().next().unwrap().parse().unwrap())
            .collect()
    }

    /// The blocks of the one object of the ADM file.
    fn blocks(&self) -> usize {
        self.axml.matches("\"AB_00031001_").count()
    }
}

/// Writes `payloads`, each with the frames of audio written after it, as a
/// decode does: its events, then its audio.
fn written(tag: &str, payloads: &[(Oamd, u64, usize)], every: bool) -> Written {
    let dir = std::env::temp_dir().join(format!("oadec-r19-events-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = Program::from_oamd(&payloads[0].0);
    let mut damf =
        DamfWriter::create(&dir, "d", &program, 48_000, &DamfOptions::default()).unwrap();
    let path = dir.join("a.wav");
    let mut adm = AdmWriter::create(&path, &program, 48_000, &AdmOptions::default()).unwrap();
    let mut timeline = Timeline::new(every);
    for (payload, base, frames) in payloads {
        timeline
            .push(payload, *base, 0, |e| {
                damf.push_event(e).unwrap();
                adm.push_event(e);
            })
            .unwrap();
        let rows = vec![[0i32; 2]; *frames];
        damf.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
        adm.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
    }
    let damf = damf.finish().unwrap();
    let adm = adm.finish().unwrap();
    let text = std::fs::read_to_string(dir.join("d.atmos.metadata")).unwrap();
    let axml = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
    std::fs::remove_dir_all(&dir).unwrap();
    let events = text.split("  - ID: ").skip(1).map(String::from).collect();
    Written {
        damf,
        events,
        adm,
        axml,
    }
}

/// Payloads at 0, 1536, 3072 …, as many frames after each.
fn in_step(payloads: &[Payload]) -> Vec<(Oamd, u64, usize)> {
    payloads
        .iter()
        .enumerate()
        .map(|(k, p)| (parsed(p), k as u64 * 1536, 1536))
        .collect()
}

/// A restatement without timing is no event, so nothing is written of it, and
/// the update after it that says what the output already holds, its ramp
/// among it, is none either. Up to 0.21.0 that one was written: the ramp of
/// the restatement, 0, stood between the two.
#[test]
fn an_update_after_a_restatement_is_no_event_when_the_output_holds_it() {
    let w = written(
        "restated",
        &in_step(&[at(10, RAMP), at(10, AT_ONCE), at(10, RAMP), at(20, RAMP)]),
        false,
    );
    assert_eq!(w.positions(10), [0, 4608], "{:?}", w.events);
    assert_eq!(w.positions(3), [0], "{:?}", w.events);
    assert_eq!(w.damf.events, 3);
    assert_eq!(w.blocks(), 2, "{}", w.axml);
    // one block after the first, so one ramp of the profile's own length
    assert_eq!(w.adm.losses.count(LossKind::RampReplaced), 1);
}

/// Another ramp after the restatement is an event, as it is without one.
#[test]
fn another_ramp_after_a_restatement_is_an_event() {
    let w = written(
        "another-ramp",
        &in_step(&[at(10, RAMP), at(10, AT_ONCE), at(10, Ramp::Code(1))]),
        false,
    );
    assert_eq!(w.positions(10), [0, 3072], "{:?}", w.events);
    assert!(
        w.events[2..]
            .iter()
            .all(|e| e.ends_with("rampLength: 512\n")),
        "{:?}",
        w.events
    );
}

/// `--all-events` asks for every update, one that changes nothing among them.
#[test]
fn every_update_is_written_when_all_are_asked_for() {
    let w = written(
        "every",
        &in_step(&[at(10, RAMP), at(10, RAMP), at(10, AT_ONCE), at(10, RAMP)]),
        true,
    );
    assert_eq!(w.positions(10), [0, 1536, 3072, 4608], "{:?}", w.events);
    assert_eq!(w.damf.events, 8);
}

/// DAMF has one `size`, the width: an update that changes only the depth or
/// the height has no field to write and is not written as an empty event. The
/// loss is said all the same, and the next change is written against what the
/// file says.
#[test]
fn a_change_without_a_field_is_said_and_writes_no_event() {
    let size = |axes: [u8; 3], x| {
        let mut p = at(x, RAMP);
        block(&mut p, 1, 0).render.size = Some(Size::Separate {
            width: axes[0],
            depth: axes[1],
            height: axes[2],
        });
        p
    };
    let w = written(
        "axes",
        &in_step(&[
            size([4, 8, 12], 10),
            size([4, 9, 12], 10),
            size([4, 9, 12], 20),
        ]),
        false,
    );
    assert_eq!(w.positions(10), [0, 3072], "{:?}", w.events);
    assert_eq!(w.damf.events, 3);
    assert_eq!(w.damf.losses.count(LossKind::SizeAxesCollapsed), 3);
    let last = w.events.last().unwrap();
    assert_eq!(last.lines().count(), 3, "the position alone: {last}");
    assert!(last.contains("    pos: ["), "{last}");
}
