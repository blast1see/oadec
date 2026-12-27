//! The events a DAMF set and an ADM file are written of, where an update is no
//! event of theirs (round 19, P13): one that says again what the output holds,
//! one whose change has no field, and one at or after the end of the audio.

mod support;

use oadec_emdf::oamd::Oamd;
use oadec_spatial::damf::DamfSummary;
use oadec_spatial::{
    AdmOptions, AdmSummary, AdmWriter, DamfOptions, DamfWriter, LossKind, Program, Timeline,
};
use oadec_synth::oamd::{Coords, Payload, Position, Ramp, Size};
use support::{block, lfe_and_object, mixed, objects, parsed};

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

/// The same with the three axes of the object's size.
fn sized(axes: [u8; 3], x: u8, ramp: Ramp) -> Payload {
    let mut p = at(x, ramp);
    block(&mut p, 1, 0).render.size = Some(Size::Separate {
        width: axes[0],
        depth: axes[1],
        height: axes[2],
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
        let rows = vec![[0i32; 3]; *frames];
        damf.write_frames(rows.iter().map(|r| &r[..]), 3).unwrap();
        adm.write_frames(rows.iter().map(|r| &r[..]), 3).unwrap();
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
    // in an ADM file too, where a change follows the repetition
    let payloads = in_step(&[at(10, RAMP), at(10, RAMP), at(20, RAMP)]);
    for (every, blocks) in [(false, 2), (true, 3)] {
        let w = written(&format!("every-adm-{every}"), &payloads, every);
        assert_eq!(w.blocks(), blocks, "{every}: {}", w.axml);
    }
}

/// The ADM file has its blocks object by object, and the examples of a loss
/// are the first in time all the same, as the DAMF set gives them.
#[test]
fn the_examples_of_the_size_axes_are_the_first_in_time() {
    let two = |depth| {
        let mut p = sized([4, depth, 12], 10, RAMP);
        p.object_count = 3;
        mixed(&mut p).dynamic_objects = 2;
        let first = objects(&mut p).objects[1].clone();
        objects(&mut p).objects.push(first);
        p
    };
    let w = written("axes-two", &in_step(&[two(8), two(9)]), false);
    for (name, losses) in [("damf", &w.damf.losses), ("adm", &w.adm.losses)] {
        assert_eq!(losses.count(LossKind::SizeAxesCollapsed), 4, "{name}");
        assert_eq!(
            losses.examples(LossKind::SizeAxesCollapsed),
            [(10, 0), (11, 0), (10, 1536)],
            "{name}"
        );
    }
}

/// DAMF has one `size`, the width: an update that changes only the depth or
/// the height has no field to write and is not written as an empty event. The
/// loss is said all the same, and the next change is written against what the
/// file says.
#[test]
fn a_change_without_a_field_is_said_and_writes_no_event() {
    let w = written(
        "axes",
        &in_step(&[
            sized([4, 8, 12], 10, RAMP),
            sized([4, 9, 12], 10, RAMP),
            sized([4, 9, 12], 20, RAMP),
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

/// An update left out for want of a field is still what the file stands for:
/// what says it again is no event and no second loss.
#[test]
fn an_update_left_out_is_what_a_later_one_is_held_to() {
    let w = written(
        "axes-again",
        &in_step(&[
            sized([4, 8, 12], 10, RAMP),
            sized([4, 9, 12], 10, RAMP),
            sized([4, 9, 12], 10, AT_ONCE),
            sized([4, 9, 12], 10, RAMP),
        ]),
        false,
    );
    assert_eq!(w.positions(10), [0], "{:?}", w.events);
    for (name, losses) in [("damf", &w.damf.losses), ("adm", &w.adm.losses)] {
        assert_eq!(
            losses.examples(LossKind::SizeAxesCollapsed),
            [(10, 0), (10, 1536)],
            "{name}"
        );
        assert_eq!(losses.count(LossKind::SizeAxesCollapsed), 2, "{name}");
    }
}

/// It has no place in the file, so an event before it in time is not out of
/// order there.
#[test]
fn an_event_before_an_update_left_out_is_in_order() {
    let payloads = [
        (parsed(&sized([4, 8, 12], 10, RAMP)), 0, 1536),
        (parsed(&sized([4, 9, 12], 10, RAMP)), 3000, 0),
        (parsed(&sized([4, 9, 12], 20, RAMP)), 2000, 1536),
    ];
    let w = written("axes-before", &payloads, false);
    assert_eq!(w.positions(10), [0, 2000], "{:?}", w.events);
    assert_eq!(w.damf.losses.count(LossKind::OutOfOrderWrittenAsIs), 0);
}

/// An event at or after the end of the audio is not written and is counted,
/// in a DAMF set as in an ADM file, and one on the last sample is written.
#[test]
fn events_at_or_after_the_end_are_dropped_and_counted() {
    let mut late = in_step(&[at(10, RAMP), at(20, RAMP), at(30, RAMP)]);
    // the last payload applies from the last sample, the end, and after it
    for (base, kept, dropped) in [(3071, 3, 0), (3072, 2, 1), (3100, 2, 1)] {
        late[2].1 = base;
        late[2].2 = 0;
        let w = written(&format!("late-{base}"), &late, false);
        assert_eq!(w.damf.frames, 3072);
        assert_eq!(w.positions(10).len(), kept, "{base}: {:?}", w.events);
        for (name, losses) in [("damf", &w.damf.losses), ("adm", &w.adm.losses)] {
            assert_eq!(
                losses.count(LossKind::EventBeyondEndDropped),
                dropped,
                "{name} {base}"
            );
            assert!(!losses.declared_loss(), "{name} {base}");
        }
        assert_eq!(w.damf.events, 1 + kept as u64);
        assert_eq!(w.blocks(), kept, "{base}");
    }
}

/// An event held for the audio before it leaves the order of the file alone,
/// and one that is dropped is not what a later one is written against.
#[test]
fn an_event_behind_one_past_the_end_is_written_whole() {
    let payloads = [
        (parsed(&at(10, RAMP)), 0, 1536),
        // past the end of the 3072 frames
        (parsed(&at(20, RAMP)), 5000, 1536),
        // before it, and at the place of the one dropped
        (parsed(&at(20, RAMP)), 2000, 0),
        (parsed(&at(20, Ramp::Code(1))), 2500, 0),
    ];
    let w = written("behind", &payloads, false);
    assert_eq!(w.positions(10), [0, 2500], "{:?}", w.events);
    let last = w.events.last().unwrap();
    assert!(last.contains("    pos: ["), "{last}");
    assert!(last.contains("    rampLength: 512\n"), "{last}");
    assert_eq!(w.damf.losses.count(LossKind::EventBeyondEndDropped), 1);
    assert_eq!(w.damf.losses.count(LossKind::OutOfOrderWrittenAsIs), 0);
}

/// The same payloads with the ramp of the one past the end after the
/// restatement: what is past the end is no state of the output, so it cannot
/// make the event before the end a repetition, in either output.
#[test]
fn an_event_that_says_what_one_past_the_end_said_is_written() {
    let payloads = [
        (parsed(&at(10, RAMP)), 0, 1536),
        // past the end of the 3072 frames
        (parsed(&at(20, RAMP)), 5000, 1536),
        // a restatement of it without timing, and what it said, in time
        (parsed(&at(20, AT_ONCE)), 2000, 0),
        (parsed(&at(20, RAMP)), 2500, 0),
    ];
    let w = written("past-the-end-again", &payloads, false);
    assert_eq!(w.positions(10), [0, 2500], "{:?}", w.events);
    assert_eq!(w.blocks(), 2, "{}", w.axml);
    for losses in [&w.damf.losses, &w.adm.losses] {
        assert_eq!(losses.count(LossKind::EventBeyondEndDropped), 1);
    }
}

/// An ADM file is in time order whatever order its events came in, so what
/// an event repeats is the one before it in time: here the one that came
/// before it is after it, and without it the object would stand at 10 until
/// 2000.
#[test]
fn an_event_is_a_repetition_of_the_one_before_it_in_time() {
    let payloads = [
        (parsed(&at(10, RAMP)), 0, 1536),
        (parsed(&at(20, RAMP)), 2000, 0),
        (parsed(&at(20, AT_ONCE)), 1000, 0),
        (parsed(&at(20, RAMP)), 1000, 1536),
    ];
    let w = written("again-in-time", &payloads, false);
    assert_eq!(w.adm.losses.count(LossKind::SamePositionSuperseded), 0);
    assert!(
        w.axml.contains("rtime=\"00:00:00.02083\""),
        "a block from sample 1000: {}",
        w.axml
    );
    assert_eq!(w.blocks(), 2, "{}", w.axml);
}

/// A set without audio does not see its end: told it, it drops and counts
/// what a set with audio does, however long before the end the event came
/// and however far past it, and otherwise it writes every event, in the order
/// they came.
#[test]
fn a_set_without_audio_drops_events_at_the_end_it_is_told() {
    let dir = std::env::temp_dir().join(format!("oadec-r19-events-told-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    const END: u64 = 400_000;
    // the third is behind the second, and the fourth is far past the end
    let at_samples = [0, 200_000, 100_000, END + 200_000, END - 1, END];
    let set = |end: Option<u64>, told_as_they_pass: bool| {
        let payloads: Vec<Oamd> = (0..at_samples.len())
            .map(|k| parsed(&at(10 + k as u8, RAMP)))
            .collect();
        let program = Program::from_oamd(&payloads[0]);
        let mut w =
            DamfWriter::create_metadata(&dir, "m", &program, 48_000, &DamfOptions::default())
                .unwrap();
        let mut timeline = Timeline::new(false);
        for (p, sample) in payloads.iter().zip(at_samples) {
            timeline
                .push(p, sample, 0, |e| w.push_event(e).unwrap())
                .unwrap();
            if told_as_they_pass {
                let rows = std::iter::repeat_n(&[][..], END as usize / at_samples.len());
                w.write_frames(rows, 0).unwrap();
            }
        }
        if let Some(end) = end {
            w.ends_at(end);
        }
        let summary = w.finish().unwrap();
        let text = std::fs::read_to_string(dir.join("m.atmos.metadata")).unwrap();
        let positions: Vec<u64> = text
            .split("  - ID: 10\n    samplePos: ")
            .skip(1)
            .map(|e| e.lines().next().unwrap().parse().unwrap())
            .collect();
        (summary, positions)
    };
    let (all, positions) = set(None, false);
    assert_eq!(positions, at_samples);
    assert_eq!(all.losses.count(LossKind::EventBeyondEndDropped), 0);
    for told_as_they_pass in [false, true] {
        let (told, positions) = set(Some(END), told_as_they_pass);
        assert_eq!(positions, [0, 200_000, 100_000, END - 1]);
        assert_eq!(told.events, 5);
        assert_eq!(told.frames, 0);
        assert_eq!(
            told.losses.examples(LossKind::EventBeyondEndDropped),
            [(10, END + 200_000), (10, END)]
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
