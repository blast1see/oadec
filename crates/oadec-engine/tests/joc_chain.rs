//! The JOC chain on its way to the renderer: the matrices of a decode against
//! `tools/joc_reference.py`, and the step from the f64 samples of the objects
//! to the 24-bit ones an object output holds (round 20, package P4).
//!
//! The last test makes the streams `tools/joc_qmf_reference.py --payloads`
//! holds to the whole chain. From the root of the repository:
//!
//! ```text
//! python tools/joc_reference.py chain p.json --config 1 --objects 16 --frames 40
//! OADEC_JOC_CHAIN=<dir>/p.json cargo test -p oadec-engine --test joc_chain -- --ignored
//! cargo run --release -p oadec-engine --example joc_tap -- p.ec3 <empty dir>
//! python tools/joc_qmf_reference.py --tables <ETSI tables> --compare-tap <dir> --payloads p.json
//! ```

mod support;

use std::path::PathBuf;

use oadec_emdf::oamd::BedChannel;
use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_engine::damf::Options;
use oadec_engine::eac3_objects::{JocCompat, JocTap, TapOptions, TapSlot, joc_pcm, joc_pcm_tapped};
use oadec_engine::object_stream::{
    ObjectColumn, ObjectEvent, ObjectSink, ObjectStreamOptions, SinkResult, decode_object_reader,
};
use oadec_engine::source::Source;
use oadec_joc::BANDS;
use oadec_synth::oamd::{
    BlockTiming, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload, Program, Ramp,
    SampleOffset, Timing,
};

use support::carrier::{self, FIXTURE_71, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Quant, write_joc};
use support::reference::{self, PayloadSymbols, TOLERANCE};

/// The payloads in the first frame groups of the carrier of their downmix
/// configuration, and none in the others.
fn stream_of(payloads: &[Option<PayloadSymbols>]) -> Vec<u8> {
    let config = payloads
        .iter()
        .flatten()
        .next()
        .expect("a payload")
        .dmx_config;
    let fixture = if config == 1 { FIXTURE_71 } else { FIXTURE_512 };
    carrier::with_containers(&carrier::fixture(fixture), |g| {
        let payload = payloads.get(g).and_then(Option::as_ref);
        let payload = payload.map(|p| (PAYLOAD_ID_JOC, reference::payload_of(p)));
        // an empty container takes the place of what the fixture carries
        let payloads: Vec<_> = payload.iter().map(|(id, p)| (*id, &p[..])).collect();
        Some(carrier::emdf_container(&payloads))
    })
    .expect("the payloads go into the carrier")
}

/// The matrices every slot of a decode met: `[frame][ts][obj][ch][sb]`.
#[derive(Default)]
struct Matrices(Vec<Vec<Vec<Vec<[f64; BANDS]>>>>);

impl JocTap for Matrices {
    fn slot(&mut self, slot: &TapSlot<'_>) {
        if slot.flush {
            return;
        }
        if slot.ts == 0 {
            self.0.push(Vec::new());
        }
        let objects = (0..slot.objects.len()).map(|o| slot.matrix(o).expect("a matrix").to_vec());
        self.0.last_mut().expect("a frame").push(objects.collect());
    }
}

/// Written into a stream, found there, parsed, and carried from frame to
/// frame by the object path itself, the symbols of every case end in the
/// matrices the reference works out, in the slot it has them in.
#[test]
fn a_decode_meets_the_matrices_of_the_reference() {
    let mut held = 0;
    for case in &reference::load().cases {
        if case.sparse_printed {
            continue; // the object path has the measured reading alone
        }
        let payloads: Vec<_> = case.frames.iter().map(|f| f.payload.clone()).collect();
        let options = Options {
            steep_as_printed: case.steep_printed,
            ..Options::default()
        };
        let mut seen = Matrices::default();
        let source = Source::memory(case.name.clone(), stream_of(&payloads));
        joc_pcm_tapped(&source, &options, TapOptions::default(), &mut seen).expect("a decode");
        // a payload of another number of objects is another programme, where
        // the object path stops: `steep-printed` has one
        let objects = |f: &reference::FrameCase| f.payload.as_ref().map(|p| p.num_objects);
        let first = objects(&case.frames[0]);
        let same = |f: &&reference::FrameCase| objects(f).is_none_or(|n| Some(n) == first);
        for (f, frame) in case.frames.iter().take_while(same).enumerate() {
            for e in &frame.expect {
                for (ts, wanted) in &e.slots {
                    for (ch, row) in wanted.iter().enumerate() {
                        for (sb, want) in row.iter().enumerate() {
                            let got = seen.0[f][*ts][e.obj][ch][sb];
                            assert!(
                                (got - want).abs() <= TOLERANCE,
                                "{}: frame {f}, object {}, slot {ts}, input {ch}, subband {sb}: \
                                 {got} against {want}",
                                case.name,
                                e.obj
                            );
                        }
                    }
                    held += 1;
                }
            }
        }
    }
    assert!(held > 1000, "{held} matrices");
}

/// The 24-bit rows of an object programme and the columns they have.
#[derive(Default)]
struct Rows {
    columns: Vec<ObjectColumn>,
    pcm: Vec<i32>,
}

impl ObjectSink for Rows {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        match event {
            ObjectEvent::Opened(config) => self.columns.clone_from(&config.columns),
            ObjectEvent::Pcm(block) => self.pcm.extend_from_slice(block.pcm),
            _ => {}
        }
        Ok(())
    }
}

/// The metadata of an LFE and `objects` objects.
fn oamd(objects: usize) -> Vec<u8> {
    let count = objects + 1;
    let timing = Timing {
        sample_offset: SampleOffset::Bits(0),
        blocks: vec![BlockTiming {
            offset_factor: 0,
            ramp: Ramp::Bits(0),
        }],
    };
    let mut payload = Payload::dynamic(count);
    payload.program = Program::DynamicOnly { lfe_present: true };
    payload
        .elements
        .push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing,
            reserved: None,
            objects: vec![vec![InfoBlock::inactive()]; count],
        })));
    payload.write().expect("a payload")
}

/// Objects and LFE at three levels, the last past full scale: every 24-bit
/// sample is the f64 one within half a step, away from zero from the middle
/// of two, and at the end of the range where the f64 one is past it.
#[test]
fn a_24_bit_sample_is_within_half_a_step_of_its_f64_one() {
    const FULL: f64 = 8_388_608.0;
    let (mut middles, mut clipped) = (0, 0);
    for objects in [1, 16] {
        for (name, gain, clipgain_x) in [("low", 0.1, 3), ("as coded", 1.0, 4), ("over", 9.0, 6)] {
            let gains: Vec<Vec<f64>> = (0..objects)
                .map(|o| {
                    (0..7)
                        .map(|ch| if ch == o % 7 { gain } else { 0.0 })
                        .collect()
                })
                .collect();
            let metadata = oamd(objects);
            let stream = carrier::with_containers(&carrier::fixture(FIXTURE_71), |g| {
                let mut spec = PayloadSpec::dense_static(1, &gains, Quant::Fine, 0, g as u16);
                spec.clipgain_x = clipgain_x;
                Some(carrier::emdf_container(&[
                    (PAYLOAD_ID_OAMD, &metadata),
                    (PAYLOAD_ID_JOC, &write_joc(&spec)),
                ]))
            })
            .expect("the payloads go into the carrier");
            let mut options = ObjectStreamOptions::default();
            options.joc_compat = JocCompat::Standard;
            let mut rows = Rows::default();
            decode_object_reader(&stream[..], &options, &mut rows).expect("the objects decode");
            let wanted = joc_pcm(&Source::memory(name, stream), &Options::default())
                .expect("the objects decode in f64");
            let columns = rows.columns.len();
            assert_eq!(columns, objects + 1);
            let (mut error, mut power, mut count) = (0.0, 0.0, 0);
            let mut peaks = Vec::new();
            let mut clipped_here = 0;
            for (c, column) in rows.columns.iter().enumerate() {
                let wanted = match column {
                    ObjectColumn::Bed { channel, .. } => {
                        assert_eq!(*channel, BedChannel::LFE);
                        wanted.lfe.as_ref().expect("an LFE")
                    }
                    ObjectColumn::Dynamic { index } => &wanted.objects[*index],
                    other => panic!("{other:?}"),
                };
                assert_eq!(rows.pcm.len(), wanted.len() * columns);
                let mut peak = 0.0f64;
                for (t, (row, v)) in rows.pcm.chunks(columns).zip(wanted).enumerate() {
                    let (i, x) = (f64::from(row[c]), v * FULL);
                    let what =
                        format!("{name}, {objects} objects, column {c}, sample {t}: {x} as {i}");
                    peak = peak.max(v.abs());
                    if x < -FULL || x > FULL - 1.0 {
                        clipped_here += 1;
                        assert_eq!(i, x.clamp(-FULL, FULL - 1.0), "{what}");
                        continue;
                    }
                    let off = i - x;
                    assert!(off.abs() <= 0.5, "{what}");
                    if off.abs() == 0.5 {
                        middles += 1;
                        assert!(i.abs() > x.abs(), "{what}");
                    }
                    error += off * off;
                    power += x * x;
                    count += 1;
                }
                peaks.push((200.0 * peak.log10()).round() / 10.0);
            }
            clipped += clipped_here;
            let db = |v: f64| 10.0 * (v / f64::from(count) / FULL / FULL).log10();
            println!(
                "{objects} objects, {name}: output {:.1} dBFS rms, rounding {:.2} dBFS, \
                 {clipped_here} of {} samples clipped, peaks {peaks:?} dBFS",
                db(power),
                db(error),
                count + clipped_here
            );
        }
    }
    println!("{middles} samples in the middle of two steps");
    assert!(middles > 100 && clipped > 100, "{middles}, {clipped}");
}

/// Writes the stream of the payloads `OADEC_JOC_CHAIN` names beside them, as
/// `.ec3`.
#[test]
#[ignore = "makes a stream for tools/joc_qmf_reference.py; OADEC_JOC_CHAIN names its payloads"]
fn write_a_stream_for_the_chain() {
    let path = PathBuf::from(std::env::var_os("OADEC_JOC_CHAIN").expect("OADEC_JOC_CHAIN"));
    let stream = stream_of(&reference::chain(&path));
    std::fs::write(path.with_extension("ec3"), stream).expect("the stream is written");
}
