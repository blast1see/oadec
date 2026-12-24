//! The `rampLength` a DAMF set gives an event is the ramp of the event, also
//! after a restatement without timing: that one sets the ramp in force to 0
//! and is no event, so the set says nothing of it, and an event that follows
//! with a ramp of 0 has to say so itself.

mod support;

use oadec_spatial::{DamfOptions, DamfWriter, ElementState, Program, Timeline};
use oadec_synth::oamd::{BasicInfo, GainCode, InfoBlock, Payload, Ramp, RenderInfo};
use support::{RAMP_1536, lfe_and_object, objects, parsed};

/// The bed channel and the object at `gain`, with `ramp` at offset 0.
fn update(gain: GainCode, ramp: Ramp) -> Payload {
    let mut p = lfe_and_object();
    objects(&mut p).timing.blocks[0].ramp = ramp;
    let basic = BasicInfo {
        gain: Some(gain),
        ..BasicInfo::UNITY
    };
    objects(&mut p).objects = vec![
        vec![InfoBlock::bed(basic)],
        vec![InfoBlock::full(basic, RenderInfo::CENTRE)],
    ];
    p
}

#[test]
fn an_event_after_an_unwritten_restatement_has_its_own_ramp() {
    const AT_ONCE: Ramp = Ramp::Code(0);
    let payloads = [
        update(GainCode::ZeroDb, RAMP_1536),
        // no event: the values in force, without timing
        update(GainCode::ZeroDb, AT_ONCE),
        // a change without a ramp; the set last said 1536
        update(GainCode::Bits(20), AT_ONCE),
        // another; the set last said 0
        update(GainCode::Bits(30), AT_ONCE),
        update(GainCode::Bits(20), RAMP_1536),
        update(GainCode::Bits(20), AT_ONCE),
        // said again, though the set last said it: as it always was
        update(GainCode::Bits(30), RAMP_1536),
    ];
    let dir = std::env::temp_dir().join(format!("oadec-damf-ramp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = Program::from_oamd(&parsed(&payloads[0]));
    let mut writer =
        DamfWriter::create_metadata(&dir, "d", &program, 48_000, &DamfOptions::default()).unwrap();
    let mut timeline = Timeline::new(false);
    let mut sent = Vec::new();
    for (k, p) in payloads.iter().enumerate() {
        timeline
            .push(&parsed(p), k as u64 * 1536, 0, |e| {
                let ramp = match &e.state {
                    ElementState::Bed(s) => s.ramp,
                    ElementState::Object(s) => s.ramp,
                };
                sent.push((e.id, e.sample_pos, ramp));
                writer.push_event(e).unwrap();
            })
            .unwrap();
    }
    writer.finish().unwrap();
    let text = std::fs::read_to_string(dir.join("d.atmos.metadata")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    for id in [3, 10] {
        let mut said = Vec::new();
        let mut read = Vec::new();
        let mut in_force = None;
        for event in text.split("  - ID: ").skip(1) {
            let mut lines = event.lines();
            if lines.next() != Some(id.to_string().as_str()) {
                continue;
            }
            let value = |name: &str| {
                event
                    .lines()
                    .find_map(|l| l.trim_start().strip_prefix(name))
                    .map(|v| v.parse::<u32>().unwrap())
            };
            let ramp = value("rampLength: ");
            in_force = ramp.or(in_force);
            said.push(ramp);
            read.push((
                id,
                u64::from(value("samplePos: ").unwrap()),
                in_force.unwrap(),
            ));
        }
        let sent: Vec<_> = sent.iter().copied().filter(|e| e.0 == id).collect();
        assert_eq!(read, sent, "element {id}: {text}");
        assert_eq!(
            said,
            [Some(1536), Some(0), None, Some(1536), Some(1536)],
            "element {id}: {text}"
        );
    }
}
