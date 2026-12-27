//! Frame groups taken out of an E-AC-3 JOC stream: where the sequence counter
//! of its payloads says they are missing, and what is left of the samples
//! and the metadata after them.
//!
//! What is expected comes from the sound stream and from the list of the
//! groups that are left, never from the decode under test.

mod support;

use std::io;

use oadec_emdf::PAYLOAD_ID_JOC;
use oadec_engine::api::{ObjectOptions, Source, Verified, VerifyOptions, decode_objects, verify};
use oadec_engine::integrity::{Missing, MissingBasis};
use oadec_engine::object_stream::{
    ObjectEnd, ObjectEvent, ObjectFinding, ObjectSink, ObjectStreamOptions, SinkResult,
    decode_object_reader,
};
use serde_json::{Value, json};
use support::carrier::{self, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Quant, write_joc};

const SCENE: &str = "../oadec-cli/tests/fixtures/authored-scene.ec3";
/// Samples in a frame group.
const GROUP: usize = 1536;
/// Frame groups after a cut in which the objects still hold something of the
/// group before it: the overlap of the core and the filter banks.
const SETTLED: usize = 1;
/// What the dither of a core with mantissas without bits comes to in the
/// objects, in steps of 24 bits: its sequence runs on over a cut, and with it
/// off the core after the cut is the sound one to the bit.
const DITHER: i32 = 1 << 10;

#[derive(Default)]
struct Objects {
    columns: usize,
    pcm: Vec<i32>,
    /// The group, the sample it takes effect at, and the payload.
    payloads: Vec<(u64, u64, String)>,
    /// The group, its first sample, the bytes skipped and the samples gone.
    gaps: Vec<(u64, u64, u64, Option<u32>)>,
}

impl ObjectSink for Objects {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        match event {
            ObjectEvent::Opened(config) => self.columns = config.columns.len(),
            ObjectEvent::Pcm(block) => self.pcm.extend_from_slice(block.pcm),
            ObjectEvent::Metadata(m) => {
                self.payloads
                    .push((m.unit, m.first_sample, format!("{:?}", m.payload)));
            }
            ObjectEvent::Finding(ObjectFinding::Gap {
                unit,
                offset,
                bytes,
                samples,
                ..
            }) => self.gaps.push((unit, offset, bytes, samples)),
            _ => {}
        }
        Ok(())
    }
}

fn read(bytes: &[u8]) -> Objects {
    let mut out = Objects::default();
    let end = decode_object_reader(bytes, &ObjectStreamOptions::default(), &mut out).unwrap();
    assert!(matches!(end, ObjectEnd::Complete(_)), "{end:?}");
    out
}

/// The byte each frame group of `stream` begins at, and its end.
fn bounds(stream: &[u8]) -> Vec<usize> {
    let starts = carrier::groups(stream).unwrap();
    let starts = starts.iter().map(|group| group[0].0);
    starts.chain([stream.len()]).collect()
}

fn places(report: &Value) -> Vec<Value> {
    let places = report["missing"].as_array().unwrap().clone();
    assert_eq!(report["missing_count"], places.len());
    places
}

/// The metadata of the DAMF set of `bytes`, one text an event, each with its
/// sample, and what the decode found missing.
fn damf_events(bytes: &[u8], tag: &str) -> (Vec<(usize, String)>, Vec<Missing>) {
    let dir = std::env::temp_dir().join(format!("missing-{tag}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let base = dir.join("set");
    let options = ObjectOptions {
        all_events: true,
        ..ObjectOptions::default()
    };
    let written = decode_objects(
        &Source::memory(tag, bytes.to_vec()),
        &base,
        &options,
        &mut io::sink(),
    )
    .unwrap();
    let text = std::fs::read_to_string(base.with_extension("atmos.metadata")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let events = text
        .split("  - ID: ")
        .skip(1)
        .map(|event| {
            let (id, rest) = event.split_once("samplePos: ").unwrap();
            let (sample, rest) = rest.split_once('\n').unwrap();
            (sample.trim().parse().unwrap(), format!("{id}{rest}"))
        })
        .collect();
    (events, written.findings().unwrap().missing().to_vec())
}

#[test]
fn objects_after_missing_groups_stay_on_their_samples() {
    for (fixture, keep, gone, noise) in [
        (SCENE, 10, 1, 0),
        (SCENE, 21, 7, 0),
        (FIXTURE_512, 9, 2, DITHER),
    ] {
        let sound = carrier::fixture(fixture);
        let at = bounds(&sound);
        let cut = [&sound[..at[keep]], &sound[at[keep + gone]..]].concat();
        let label = format!("{fixture}: {gone} groups from {keep}");
        let whole = read(&sound);
        assert!(whole.gaps.is_empty(), "{label}: {:?}", whole.gaps);
        let left = read(&cut);
        let samples = gone * GROUP;
        assert_eq!(
            left.gaps,
            [(keep as u64, at[keep] as u64, 0, Some(samples as u32))],
            "{label}"
        );

        // nothing drifts: the output is the groups that are left, and every
        // sample of theirs is where the ones before it put it
        let width = left.columns;
        assert_eq!(left.pcm.len() + samples * width, whole.pcm.len(), "{label}");
        let before = (keep - 1) * GROUP * width;
        assert!(left.pcm[..before] == whole.pcm[..before], "{label}");
        let settled = (keep + SETTLED) * GROUP;
        let after = &left.pcm[settled * width..];
        let sound_after = &whole.pcm[(settled + samples) * width..];
        assert_eq!(after.len(), sound_after.len(), "{label}");
        let off = after.iter().zip(sound_after);
        let off = off.map(|(a, b)| (a - b).abs()).max().unwrap();
        assert!(off <= noise, "{label}: {off} off after the cut");
        assert!(after.iter().any(|x| x.abs() > 100 * DITHER), "{label}");

        // and so is every payload, whichever group it came in
        let of = |all: &Objects, first: usize, back: usize| -> Vec<_> {
            all.payloads
                .iter()
                .filter(|p| p.0 as usize >= first)
                .map(|p| (p.0 - back as u64, p.1 - (back * GROUP) as u64, p.2.clone()))
                .collect()
        };
        let after = of(&left, keep, 0);
        assert!(!after.is_empty(), "{label}");
        assert!(after == of(&whole, keep + gone, gone), "{label}");

        // the events of a DAMF set, with their gains and their ramps
        let tag = format!("{keep}-{gone}");
        let place = Missing {
            byte_offset: at[keep] as u64,
            sample: Some((keep * GROUP) as u64),
            samples: Some(samples as u64),
            filled: false,
            unfilled: None,
            basis: MissingBasis::JocSequence,
        };
        let set = |bytes: &[u8], from: usize, back: usize, which: &str| -> Vec<_> {
            let (events, missing) = damf_events(bytes, &format!("{tag}-{which}"));
            let told: &[Missing] = if which == "cut" { &[place] } else { &[] };
            assert_eq!(missing, told, "{label}: {which}");
            events
                .into_iter()
                .filter(|(sample, _)| *sample >= from)
                .map(|(sample, event)| (sample - back, event))
                .collect()
        };
        let from = settled;
        let after = set(&cut, from, 0, "cut");
        assert!(!after.is_empty(), "{label}");
        assert_eq!(
            after,
            set(&sound, from + samples, samples, "sound"),
            "{label}"
        );

        let report = verify(&Source::memory("cut", cut), &VerifyOptions::default()).unwrap();
        assert!(report.clean(), "{label}");
        assert_eq!(
            places(&report.json().unwrap().unwrap()),
            [place.to_json()],
            "{label}"
        );
        let Verified::Ac3(report) = report else {
            panic!("{label}: not of the AC-3 family");
        };
        assert_eq!(report.findings().missing(), [place], "{label}");
    }
}

/// A stream of 2600 groups whose counters go round twice, cut, joined and
/// damaged all over: every place is told, with the length the counter
/// gives, and nothing else is.
#[test]
fn a_long_stream_cut_and_joined_all_over_is_told_place_by_place() {
    let fixture = carrier::fixture(FIXTURE_512);
    let at = bounds(&fixture);
    let groups = at.len() - 1;
    let with_counter = |group: usize, seq: u16| {
        let payload = write_joc(&PayloadSpec::selection(4, Quant::Coarse, 0, seq));
        let container = carrier::emdf_container(&[(PAYLOAD_ID_JOC, &payload)]);
        let one = &fixture[at[group % groups]..at[group % groups + 1]];
        carrier::with_containers(one, |_| Some(container.clone())).unwrap()
    };
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    let mut seq = 0u16;
    let mut state = 0x2545_F491u32;
    let mut kept = 0usize;
    let mut turned = 0;
    let mut step = |seq: &mut u16, n: u32| {
        for _ in 0..n {
            turned += u32::from(*seq == 1023);
            *seq = *seq % 1023 + 1;
        }
    };
    while kept < 2600 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let place = |samples: Option<u32>| {
            json!({
                "byte_offset": bytes.len(),
                "sample": kept * GROUP,
                "samples": samples.map(|n| n as usize * GROUP),
                "filled": false,
                "basis": "joc_sequence_counter",
            })
        };
        if kept > 0 && kept.is_multiple_of(13) {
            match state % 5 {
                // groups cut out, up to the longest cut that reads as one
                0 | 1 => {
                    let gone = [1, 2, 60, 511][(state >> 8) as usize % 4];
                    expected.push(place(Some(gone)));
                    step(&mut seq, gone);
                }
                // a longer one reads as a step back as well
                2 => {
                    expected.push(place(None));
                    step(&mut seq, 512 + (state >> 8) % 400);
                }
                // another stream begins
                3 => seq = 0,
                // bytes of no frame, and nothing is gone
                _ => bytes.extend_from_slice(&[0x55; 77]),
            }
        }
        bytes.extend(with_counter(kept, seq));
        step(&mut seq, 1);
        kept += 1;
    }
    assert!(turned >= 2, "the counter came round {turned} times");
    assert!(expected.len() > 80, "{} places", expected.len());
    let source = Source::memory("long", bytes.clone());
    let report = verify(&source, &VerifyOptions::default())
        .unwrap()
        .json()
        .unwrap()
        .unwrap();
    assert_eq!(report["samples"], kept * GROUP, "nothing drifts");
    let told = places(&report);
    for (told, expected) in told.iter().zip(&expected) {
        assert_eq!(told, expected);
    }
    assert_eq!(told.len(), expected.len());
}

/// `verify` holds a frame to the sync word after it, so that it skips a whole
/// one right before bytes of no frame, which a decode reads: it does not say
/// a length then, and does where the bytes had no room for a group.
#[test]
fn a_group_that_only_verify_skips_is_of_no_known_length() {
    let sound = carrier::fixture(SCENE);
    let at = bounds(&sound);
    let junk = [0x55; 200];
    let put_in = [&sound[..at[20]], &junk, &sound[at[20]..]].concat();
    assert!(read(&put_in).gaps.iter().all(|gap| gap.3.is_none()));
    let place = |byte: usize, sample: usize, samples: Option<usize>| {
        json!({
            "byte_offset": byte,
            "sample": sample * GROUP,
            "samples": samples,
            "filled": false,
            "basis": "joc_sequence_counter",
        })
    };
    let told = |bytes: Vec<u8>| {
        let report = verify(&Source::memory("junk", bytes), &VerifyOptions::default()).unwrap();
        assert!(!report.clean());
        places(&report.json().unwrap().unwrap())
    };
    assert_eq!(told(put_in), [place(at[20] + 200, 19, None)]);

    // the head of a group that is cut off is shorter than one
    let half = at[20] + 700;
    let cut_off = [&sound[..half], &sound[at[21]..]].concat();
    assert_eq!(told(cut_off), [place(half, 20, Some(GROUP))]);
}

/// Without a JOC payload nothing counts the frames: bytes skipped between
/// two groups are a place of unknown length, and those before the first are
/// none.
#[test]
fn skipped_bytes_of_a_stream_without_joc_are_of_no_known_length() {
    let sound = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-48000.ec3");
    let at = bounds(&sound);
    let junk = [0x55; 90];
    let told = |bytes: Vec<u8>| {
        let report = verify(&Source::memory("junk", bytes), &VerifyOptions::default()).unwrap();
        assert!(!report.clean());
        places(&report.json().unwrap().unwrap())
    };
    // the group right before the bytes is skipped with them, so here the
    // stream begins behind them
    let at_the_start = [&sound[..at[1]], &junk, &sound[at[1]..]].concat();
    assert_eq!(told(at_the_start), [] as [Value; 0]);
    let put_in = [&sound[..at[4]], &junk, &sound[at[4]..]].concat();
    let places = told(put_in);
    assert_eq!(places.len(), 1);
    assert_eq!(places[0]["byte_offset"], at[4] + 90);
    assert_eq!(places[0]["samples"], Value::Null);
    assert_eq!(places[0]["basis"], "skipped_bytes");
}

/// An access unit taken out of a TrueHD stream is told at the restart header
/// after it, in samples and with no bytes.
#[test]
fn an_access_unit_that_only_the_clock_misses_is_told_as_a_gap() {
    let sound = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.mlp");
    let mut at = 0;
    let mut units = Vec::new();
    while at < sound.len() {
        let words = usize::from(sound[at] & 0x0F) << 8 | usize::from(sound[at + 1]);
        units.push(&sound[at..at + 2 * words]);
        at += 2 * words;
    }
    assert!(read(&sound).gaps.is_empty());
    let sync = |unit: &&[u8]| unit[4..8] == [0xF8, 0x72, 0x6F, 0xBA];
    let next = 1 + units[1..].iter().position(sync).unwrap();
    units.remove(next - 5);
    let offset: usize = units[..next - 1].iter().map(|unit| unit.len()).sum();
    let left = read(&units.concat());
    assert_eq!(left.gaps, [(next as u64 - 1, offset as u64, 0, Some(40))]);
}
