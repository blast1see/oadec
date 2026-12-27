//! Frame groups taken out of an E-AC-3 JOC stream: where the sequence counter
//! of its payloads says they are missing, and what is left of the samples
//! and the metadata after them.
//!
//! What is expected comes from the sound stream and from the list of the
//! groups that are left, never from the decode under test.

mod support;

use std::io;

use oadec_emdf::PAYLOAD_ID_JOC;
use oadec_engine::api::{
    ObjectOptions, PcmOptions, PcmSink, Source, Verified, VerifyOptions, WavSpec, decode_objects,
    decode_pcm, verify,
};
use oadec_engine::integrity::{Missing, MissingBasis};
use oadec_engine::object_stream::{
    ObjectEnd, ObjectEvent, ObjectFinding, ObjectSink, ObjectStreamOptions, SinkResult,
    decode_object_reader,
};
use oadec_engine::stream::{PcmFrame, StreamEvent, StreamOptions, StreamSink, decode_reader};
use serde_json::{Value, json};
use support::carrier::{self, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Quant, write_joc};

const SCENE: &str = "../oadec-cli/tests/fixtures/authored-scene.ec3";
const NO_JOC: &str = "../oadec-eac3/tests/fixtures/eac3-20-48000.ec3";
const NO_JOC_44100: &str = "../oadec-eac3/tests/fixtures/eac3-20-44100.ec3";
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

/// `n` bytes of no frame.
fn junk(n: usize) -> Vec<u8> {
    vec![0x55; n]
}

/// The text of a report has a line for each of `places`.
fn check_text(text: &[u8], places: &[Value]) {
    let text = std::str::from_utf8(text).unwrap();
    let lines = text.lines().filter_map(|l| l.strip_prefix("missing: "));
    let lines: Vec<_> = lines.collect();
    assert_eq!(lines.len(), places.len().min(21), "{text}");
    for (line, place) in lines.iter().zip(places).take(20) {
        let before = format!(" before byte {} ", place["byte_offset"]);
        assert!(line.contains(&before), "{line}: {place}");
    }
}

/// What `verify` says is missing from `bytes`, the same whether it makes the
/// samples or not, and in its text.
fn verified(bytes: &[u8]) -> Vec<Value> {
    let told = |decode| {
        let options = VerifyOptions {
            decode,
            ..VerifyOptions::default()
        };
        let report = verify(&Source::memory("stream", bytes.to_vec()), &options).unwrap();
        let places = places(&report.json().unwrap().unwrap());
        let mut text = Vec::new();
        report.print(false, &mut text, &mut io::sink()).unwrap();
        check_text(&text, &places);
        places
    };
    let places = told(false);
    assert_eq!(told(true), places, "with samples");
    places
}

/// A place as a report has it, before output group `group`.
fn place(byte: usize, group: usize, groups: Option<usize>, basis: &str) -> Value {
    json!({
        "byte_offset": byte,
        "sample": group * GROUP,
        "samples": groups.map(|n| n * GROUP),
        "filled": false,
        "basis": basis,
    })
}

const COUNTER: &str = "joc_sequence_counter";

/// Counts the samples a decode gives.
#[derive(Default)]
struct Counted {
    row: usize,
    bytes: usize,
}

impl PcmSink for Counted {
    fn states_the_channels(&self) -> bool {
        false
    }

    fn begin(&mut self, spec: WavSpec) -> io::Result<()> {
        self.row = usize::from(spec.channels) * spec.sample.bytes();
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.bytes += bytes.len();
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn nothing(&mut self) {}
}

/// A decode of a stream as it arrives, for its end alone.
struct Unheard;

impl StreamSink for Unheard {
    fn event(&mut self, _: &StreamEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn pcm(&mut self, _: PcmFrame<'_>) -> anyhow::Result<()> {
        Ok(())
    }
}

/// What a decode of the channels of `bytes` finds missing, and how many
/// samples it gives, the same from a source and as the bytes arrive.
fn decoded(bytes: &[u8]) -> (Vec<Value>, usize) {
    let mut sink = Counted::default();
    let source = Source::memory("stream", bytes.to_vec());
    let pcm = decode_pcm(&source, &PcmOptions::default(), &mut sink, &mut io::sink()).unwrap();
    let missing = pcm.findings().unwrap().missing().to_vec();
    let places: Vec<_> = missing.iter().map(Missing::to_json).collect();
    let samples = sink.bytes / sink.row;

    let from = Box::new(io::Cursor::new(bytes.to_vec()));
    let end = decode_reader(from, StreamOptions::new("stream"), &mut Unheard).unwrap();
    let arrived = end.findings.missing().iter().map(Missing::to_json);
    assert_eq!(arrived.collect::<Vec<_>>(), places, "as the bytes arrive");
    assert_eq!(end.samples, samples as u64, "as the bytes arrive");
    let mut text = Vec::new();
    end.report_findings(&mut text).unwrap();
    check_text(&text, &places);
    (places, samples)
}

/// The access units of a TrueHD stream.
fn units(stream: &[u8]) -> Vec<&[u8]> {
    let mut at = 0;
    let mut units = Vec::new();
    while at < stream.len() {
        let words = usize::from(stream[at] & 0x0F) << 8 | usize::from(stream[at + 1]);
        units.push(&stream[at..at + 2 * words]);
        at += 2 * words;
    }
    units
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

    // with bytes of no frame in the place of a group the decode, which skips
    // no whole one, knows that one is missing
    let gone = junk.repeat(20);
    assert!(gone.len() > at[21] - at[20]);
    let replaced = [&sound[..at[20]], &gone, &sound[at[21]..]].concat();
    let next = at[20] + gone.len();
    assert_eq!(told(replaced.clone()), [place(next, 19, None)]);
    assert_eq!(decoded(&replaced).0, [place(next, 20, Some(GROUP))]);
}

/// Without a JOC payload nothing counts the frames: bytes skipped between
/// two groups are a place of unknown length, and those before the first are
/// none.
#[test]
fn skipped_bytes_of_a_stream_without_joc_are_of_no_known_length() {
    let sound = carrier::fixture(NO_JOC);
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
    let mut units = units(&sound);
    assert!(read(&sound).gaps.is_empty());
    let sync = |unit: &&[u8]| unit[4..8] == [0xF8, 0x72, 0x6F, 0xBA];
    let next = 1 + units[1..].iter().position(sync).unwrap();
    units.remove(next - 5);
    let offset: usize = units[..next - 1].iter().map(|unit| unit.len()).sum();
    let left = read(&units.concat());
    assert_eq!(left.gaps, [(next as u64 - 1, offset as u64, 0, Some(40))]);

    // and where bytes were put in, that nothing is missing
    let mut units = self::units(&sound);
    let offset: usize = units[..next].iter().map(|unit| unit.len()).sum();
    let junk = junk(90);
    units.insert(next, &junk);
    let put_in = read(&units.concat());
    assert_eq!(put_in.gaps, [(next as u64, offset as u64, 90, Some(0))]);
}

/// Bytes skipped elsewhere say nothing of how long a frame group is: the
/// group `verify` skips right before a few is a whole one all the same.
#[test]
fn bytes_skipped_earlier_do_not_make_a_group_longer() {
    let sound = carrier::fixture(SCENE);
    let at = bounds(&sound);
    let bytes = [
        &sound[..at[5]],
        &junk(60_000),
        &sound[at[5]..at[20]],
        &junk(90),
        &sound[at[20]..],
    ]
    .concat();
    let first = place(at[5] + 60_000, 4, None, COUNTER);
    let second = place(at[20] + 60_090, 18, None, COUNTER);
    assert_eq!(verified(&bytes), [first, second]);
}

/// Bytes with room for more than half a turn of the counter leave it open how
/// often it came round, wherever they lie since the last payload.
#[test]
fn bytes_for_half_a_turn_leave_every_length_open() {
    let sound = carrier::fixture(SCENE);
    let at = bounds(&sound);
    let long = junk(600 * (at[1] - at[0]));
    let mut damaged = sound[at[10]..at[11]].to_vec();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 0x55;
    for (label, before, between, after) in [
        ("right before the place", &sound[..at[10]], &[][..], at[11]),
        (
            "before a concealed group",
            &sound[..at[10]],
            &damaged,
            at[12],
        ),
        ("after the second group", &sound[..at[2]], &[], at[3]),
        (
            "after bytes that hide it",
            &[
                &sound[..at[2]],
                &junk(4 * long.len()),
                &sound[at[2]..at[10]],
            ]
            .concat(),
            &[],
            at[11],
        ),
    ] {
        let start = before.len() + long.len() + between.len();
        let bytes = [before, &long, between, &sound[after..]].concat();
        let (places, _) = decoded(&bytes);
        let last = places.last().unwrap_or_else(|| panic!("{label}"));
        assert_eq!(last["byte_offset"], start, "{label}");
        assert_eq!(last["samples"], Value::Null, "{label}");
        let gaps = read(&bytes).gaps;
        assert!(gaps.iter().all(|gap| gap.3.is_none()), "{label}: {gaps:?}");
        let (_, damf) = damf_events(&bytes, "turn");
        assert_eq!(damf.last().unwrap().samples, None, "{label}");
    }
}

/// The counter goes up with every payload, so that a group with two of them
/// is two steps of it, a concealed one as well: how many groups are gone is
/// not said.
#[test]
fn groups_of_two_payloads_have_no_known_length() {
    let fixture = carrier::fixture(FIXTURE_512);
    let at = bounds(&fixture);
    let group = |i: usize, seqs: &[u16]| {
        let payloads: Vec<_> = seqs
            .iter()
            .map(|&seq| write_joc(&PayloadSpec::selection(4, Quant::Coarse, 0, seq)))
            .collect();
        let payloads: Vec<_> = payloads.iter().map(|p| (PAYLOAD_ID_JOC, &p[..])).collect();
        let container = carrier::emdf_container(&payloads);
        carrier::with_containers(&fixture[at[i]..at[i + 1]], |_| Some(container.clone())).unwrap()
    };
    let stream = |groups: &[&[u16]]| -> Vec<Vec<u8>> {
        let groups = groups.iter().enumerate();
        groups.map(|(i, seqs)| group(i, seqs)).collect()
    };
    let gone = stream(&[&[1, 2], &[3, 4], &[7, 8], &[9, 10]]);
    let byte = gone[..2].concat().len();
    assert_eq!(verified(&gone.concat()), [place(byte, 2, None, COUNTER)]);
    let held = stream(&[&[1, 2], &[3, 4], &[], &[7, 8], &[9, 10]]);
    assert_eq!(verified(&held.concat()), [] as [Value; 0]);
}

/// A decode holds a group back until the one after it begins: bytes skipped
/// before each of two groups are two places.
#[test]
fn bytes_before_each_of_two_groups_are_two_places() {
    let sound = carrier::fixture(NO_JOC);
    let at = bounds(&sound);
    let bytes = [
        &sound[..at[4]],
        &junk(90),
        &sound[at[4]..at[5]],
        &junk(70),
        &sound[at[5]..],
    ]
    .concat();
    let (places, samples) = decoded(&bytes);
    let first = place(at[4] + 90, 4, None, "skipped_bytes");
    let second = place(at[5] + 160, 5, None, "skipped_bytes");
    assert_eq!(places, [first, second]);
    assert_eq!(samples, (at.len() - 1) * GROUP);
}

/// Where the sampling frequency changes another stream begins, with a counter
/// of its own. A decode ends there and tells nothing of what it did not write.
#[test]
fn a_counter_does_not_count_on_at_another_sampling_frequency() {
    let with_counter = |fixture: &str, first: u16| {
        let sound = carrier::fixture(fixture);
        carrier::with_containers(&sound, |group| {
            let seq = first + group as u16;
            let payload = write_joc(&PayloadSpec::selection(4, Quant::Coarse, 0, seq));
            Some(carrier::emdf_container(&[(PAYLOAD_ID_JOC, &payload)]))
        })
        .unwrap()
    };
    let before = with_counter(NO_JOC, 0);
    let after = with_counter(NO_JOC_44100, 15);
    let groups = bounds(&before).len() - 1;
    let at = bounds(&after);
    let cut = [&before[..], &after[..at[4]], &after[at[5]..]].concat();
    let gone = place(before.len() + at[4], groups + 4, Some(1), COUNTER);
    assert_eq!(verified(&cut), [gone]);
    assert_eq!(decoded(&cut), (vec![], groups * GROUP));

    // bytes skipped there are of no length anything counts
    let joined = [&before[..], &junk(90), &after].concat();
    let skipped = place(before.len() + 90, groups - 1, None, "skipped_bytes");
    assert_eq!(verified(&joined), [skipped]);

    // the reader of the objects stops there, and names no gap
    let scene = carrier::fixture(SCENE);
    let mut out = Objects::default();
    let bytes = [&scene[..], &after].concat();
    let end = decode_object_reader(&bytes[..], &ObjectStreamOptions::default(), &mut out).unwrap();
    assert!(matches!(end, ObjectEnd::Stopped { .. }), "{end:?}");
    assert_eq!(out.gaps, []);
}

/// Units cut out between two restart headers are told however long the cut:
/// from half the range of the clock on the jump behind it reads as a sound
/// branch, and the bytes stopped arriving at a unit that begins none.
#[test]
fn a_cut_of_half_the_clock_and_more_is_told() {
    let sound = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.mlp");
    let all = units(&sound);
    for (gone, samples, sound) in [
        (818, Some(818 * 40), false),
        (819, Some(819 * 40), true),
        (820, None, true),
        (1200, None, true),
        (1637, None, true),
        (1800, None, true),
    ] {
        let left = [&all[..10], &all[10 + gone..]].concat();
        let bytes = left.concat();
        let report = verify(
            &Source::memory("cut", bytes.clone()),
            &VerifyOptions::default(),
        );
        let report = report.unwrap().json().unwrap().unwrap();
        let rules = report["diagnostics"]["rules"].as_array().unwrap();
        let invalid = rules.iter().any(|r| r["id"] == "timing.invalid_branch");
        assert_eq!(invalid, !sound, "{gone}: the verdict on the jump");
        let told = places(&report);
        let sync = |unit: &&[u8]| unit[4..8] == [0xF8, 0x72, 0x6F, 0xBA];
        let next = 10 + left[10..].iter().position(sync).unwrap();
        let byte = left[..next].concat().len();
        let expected = json!({
            "byte_offset": byte,
            "sample": null,
            "samples": samples,
            "filled": false,
            "basis": "output_timing",
        });
        assert_eq!(told, [expected], "{gone}");
        let length = samples.map(|n| n as u32);
        assert_eq!(
            read(&bytes).gaps,
            [(next as u64, byte as u64, 0, length)],
            "{gone}"
        );
        let (decoded, _) = decoded(&bytes);
        assert_eq!(decoded.len(), 1, "{gone}");
        assert_eq!(decoded[0]["samples"], told[0]["samples"], "{gone}");
        assert_eq!(decoded[0]["sample"], next * 40, "{gone}");
    }
}
