mod support;

/// The example renderer, under the exam in `render`.
#[allow(dead_code)]
#[path = "../examples/object_render.rs"]
mod object_render;
#[path = "object_stream/render.rs"]
mod render;

use std::{
    cell::Cell,
    io::{self, Read},
};

use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_engine::{
    api::{ObjectOptions, OnBurst, Source, VerifyOptions, decode_objects, verify},
    integrity::DeliveryStatus,
    object_stream::{
        BedChannel, CarrierCrc, ObjectCodec, ObjectColumn, ObjectConfig, ObjectEnd, ObjectError,
        ObjectEvent, ObjectFinding, ObjectSink, ObjectStop, ObjectStopReason, ObjectStreamOptions,
        OnCrcError, SinkResult, decode_object_reader,
    },
    output::not_taken_back,
    stream::{
        LayoutChange, PcmFrame, SinkResult as SinkOf, StreamDecoder, StreamEvent, StreamOptions,
        StreamSink,
    },
};
use oadec_spatial::{Timeline, program::ElementState};
use oadec_synth::{
    Above, Coding, Family, Layout, Sixteen, UnitPlan,
    bits::BitWriter,
    oamd::{
        BlockTiming, ElementBody, ElementMd, ElementSize, InfoBlock, ObjectElement, Payload, Ramp,
        SampleOffset, Timing, put_variable_bits,
    },
};

use support::{
    carrier::{self, FIXTURE_71, FIXTURE_512},
    joc_writer::{PayloadSpec, Quant, write_joc},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Capture {
    configuration: Option<ObjectConfig>,
    events: Vec<String>,
    pcm: Vec<i32>,
    groups: Vec<(u64, CarrierCrc)>,
    payloads: Vec<(u64, usize, u64, u64)>,
    matches: Vec<usize>,
    blocks: Vec<usize>,
    /// The unit told of last, and what of it: 0 a finding, 1 metadata, 2 PCM.
    place: (u64, u8),
    change: Option<ObjectStop>,
    /// The unit of each gap, the samples delivered before it and its place.
    gaps: Vec<(u64, u64, u64)>,
    /// What the findings come to in `ObjectStats::errors`.
    errors: u64,
}

impl Capture {
    /// Holds the order that is promised: unit after unit, for each its
    /// findings, its metadata, its PCM, and nothing behind a change of
    /// configuration.
    fn in_order(&mut self, event: &ObjectEvent<'_>) {
        assert!(self.change.is_none(), "behind the change: {event:?}");
        let place = match event {
            ObjectEvent::Finding(finding) => match finding {
                ObjectFinding::Branch { unit, .. }
                | ObjectFinding::Duplicate { unit, .. }
                | ObjectFinding::Gap { unit, .. }
                | ObjectFinding::CarrierCrc { unit, .. }
                | ObjectFinding::Damaged { unit, .. } => (*unit, 0),
                ObjectFinding::ConfigChange(stop) => {
                    self.change = Some((*stop).clone());
                    (stop.unit, 0)
                }
                // of no unit, but not between the metadata and the PCM of one
                _ => {
                    assert_ne!(self.place.1, 1, "{event:?}");
                    return;
                }
            },
            ObjectEvent::Metadata(m) => (m.unit, 1),
            ObjectEvent::Pcm(block) => (block.unit, 2),
            _ => {
                assert_eq!(self.place.1, 0, "{event:?}");
                return;
            }
        };
        assert!(place >= self.place, "{event:?} behind {:?}", self.place);
        self.place = place;
    }

    /// Holds the numbers of a finding: its first sample is what was delivered
    /// before it, and a damage is counted.
    fn counted(&mut self, finding: &ObjectFinding<'_>) {
        let columns = self.configuration.as_ref().map_or(1, |c| c.columns.len());
        let delivered = (self.pcm.len() / columns) as u64;
        match *finding {
            ObjectFinding::Gap {
                unit,
                first_sample,
                at_sample,
                ..
            } => {
                assert_eq!(first_sample, delivered, "{finding:?}");
                self.gaps.push((unit, first_sample, at_sample));
                self.errors += 1;
            }
            ObjectFinding::Branch { first_sample, .. }
            | ObjectFinding::Duplicate { first_sample, .. }
            | ObjectFinding::MissedOutput { first_sample, .. } => {
                assert_eq!(first_sample, delivered, "{finding:?}");
            }
            ObjectFinding::Damaged { count, .. } => {
                assert!(count > 0, "{finding:?}");
                self.errors += count;
            }
            ObjectFinding::CarrierCrc { status, .. } => {
                self.errors += u64::from(status != CarrierCrc::Valid);
            }
            _ => {}
        }
    }

    /// Holds what the call returned to what it told.
    fn ended_as_told(&self, end: &ObjectEnd) {
        let stats = match end {
            ObjectEnd::Complete(stats) => {
                assert_eq!(self.change, None);
                stats
            }
            ObjectEnd::Stopped { stats, change, .. } => {
                assert_eq!(self.change.as_ref(), Some(change));
                stats
            }
            _ => unreachable!("unexpected end: {end:?}"),
        };
        let config = self.configuration.as_ref().unwrap();
        assert_eq!(
            stats.samples as usize * config.columns.len(),
            self.pcm.len()
        );
        assert_eq!(stats.payloads as usize, self.payloads.len());
        assert_eq!(stats.errors, self.errors);
        // the place of a gap, where the unit after it brings metadata
        for &(unit, first_sample, at_sample) in &self.gaps {
            match config.codec {
                ObjectCodec::TrueHd => assert_eq!(at_sample, first_sample),
                _ => assert!(at_sample >= first_sample),
            }
            for payload in self.payloads.iter().filter(|p| p.0 == unit) {
                assert_eq!(payload.2, at_sample);
            }
        }
    }
}

impl ObjectSink for Capture {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        self.in_order(&event);
        if let ObjectEvent::Finding(finding) = &event {
            self.counted(finding);
        }
        match event {
            ObjectEvent::Opened(config) => {
                assert!(self.configuration.replace(config.clone()).is_none());
                assert_eq!((config.section, config.first_sample), (0, 0));
            }
            ObjectEvent::Finding(ObjectFinding::CarrierCrc { unit, status, .. }) => {
                self.groups.push((unit, status));
            }
            ObjectEvent::Metadata(m) => {
                let config = self.configuration.as_ref().unwrap();
                let mut timeline = Timeline::new(true);
                if config.codec == ObjectCodec::TrueHd {
                    timeline.set_truehd_rate(config.sample_rate);
                }
                assert_eq!(
                    m.first_sample,
                    timeline.payload_start(m.base_sample, u64::from(m.container_offset), m.payload),
                );
                self.payloads
                    .push((m.unit, m.ordinal, m.base_sample, m.first_sample));
                self.matches.push(m.matched_columns);
            }
            ObjectEvent::Pcm(block) => {
                let config = self.configuration.as_ref().unwrap();
                assert_eq!(block.first_sample as usize * block.columns, self.pcm.len());
                assert_eq!(block.columns, config.columns.len());
                assert!(block.frames > 0);
                assert_eq!(block.frames * block.columns, block.pcm.len());
                self.blocks.push(block.frames);
                self.pcm.extend_from_slice(block.pcm);
                self.events
                    .push(format!("pcm {} {}", block.unit, block.first_sample));
                return Ok(());
            }
            ObjectEvent::Finding(_) => {}
            _ => unreachable!("unexpected experimental event: {event:?}"),
        }
        self.events.push(format!("{event:?}"));
        Ok(())
    }
}

struct Cut<'a> {
    bytes: &'a [u8],
    chunks: &'a [usize],
    index: usize,
}

impl Read for Cut<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.chunks[self.index % self.chunks.len()]);
        self.index += 1;
        self.bytes.read(&mut buf[..n])
    }
}

fn read(bytes: &[u8], chunks: &[usize]) -> (ObjectEnd, Capture) {
    read_with(bytes, chunks, &ObjectStreamOptions::default())
}

fn read_with(
    bytes: &[u8],
    chunks: &[usize],
    options: &ObjectStreamOptions,
) -> (ObjectEnd, Capture) {
    let mut out = Capture::default();
    let reader = Cut {
        bytes,
        chunks,
        index: 0,
    };
    let reader = io::BufReader::with_capacity(4 << 20, reader);
    let end = decode_object_reader(reader, options, &mut out).unwrap();
    out.ended_as_told(&end);
    (end, out)
}

fn payload(objects: usize) -> Vec<u8> {
    payload_spec(objects).write().unwrap()
}

fn payload_spec(objects: usize) -> Payload {
    Payload {
        elements: vec![ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Bits(7),
                blocks: vec![BlockTiming {
                    offset_factor: 1,
                    ramp: Ramp::Code(1),
                }],
            },
            reserved: None,
            objects: vec![vec![InfoBlock::inactive()]; objects],
        }))],
        ..Payload::dynamic(objects)
    }
}

/// An Evolution frame of `payloads`, each with a container offset of 5.
fn evolution(payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.put(2, 0);
    w.put(3, 0);
    for payload in payloads {
        w.put(5, u64::from(PAYLOAD_ID_OAMD));
        w.put_bool(true);
        put_variable_bits(&mut w, 11, 2, 5).unwrap();
        for _ in 0..3 {
            w.put_bool(false);
        }
        w.put_bool(true);
        put_variable_bits(&mut w, 8, 16, payload.len() as u64).unwrap();
        w.put_bytes(payload);
    }
    w.put(5, 0);
    w.put(4, 0);
    w.align(8);
    w.into_bytes()
}

fn truehd(rate: u32, count: usize) -> Vec<u8> {
    truehd_with_layout(rate, count, 10)
}

fn truehd_with_layout(rate: u32, count: usize, declared_columns: u8) -> Vec<u8> {
    const COLUMNS: usize = 10;
    let sixteen = Sixteen {
        channel_count: Some(declared_columns - 1),
        content_description: 0b100,
        lfe_only: false,
        assignment: 0,
        isf: 0,
        dynamic_object_count: declared_columns - 1,
    };
    let samples = rate as usize / 1200 * count;
    let pcm: Vec<_> = (0..COLUMNS)
        .map(|ch| oadec_synth::signal::noise(samples, 16, ch as u64 + 1))
        .collect();
    truehd_of(rate, sixteen, &pcm, |unit| {
        vec![payload(COLUMNS); [2, 0, 1][unit % 3]]
    })
}

/// A TrueHD stream of the ten columns of `pcm`, with the payloads
/// `payloads_of` gives each access unit.
fn truehd_of(
    rate: u32,
    sixteen: Sixteen,
    pcm: &[Vec<i32>],
    payloads_of: impl Fn(usize) -> Vec<Vec<u8>>,
) -> Vec<u8> {
    let mut layout = Layout::new(Family::TrueHd, rate, 2);
    layout.above = vec![Above::new(4), Above::new(2), Above::objects(2)];
    layout.sixteen = Some(sixteen);
    let n = layout.samples_per_unit();
    let count = pcm[0].len() / n;
    let coding: [Coding; 4] = std::array::from_fn(|_| Coding::default());
    let plan = UnitPlan::uniform(&[n], &coding[..2])
        .over(UnitPlan::uniform(&[n], &coding))
        .over(UnitPlan::uniform(&[n], &coding[..2]))
        .over(UnitPlan::uniform(&[n], &coding[..2]));
    let stream = oadec_synth::write(&layout, &vec![plan; count], pcm).unwrap();
    let mut result = Vec::new();
    for (i, (&start, end)) in stream
        .unit_offsets
        .iter()
        .zip(
            stream
                .unit_offsets
                .iter()
                .skip(1)
                .copied()
                .chain([stream.bytes.len()]),
        )
        .enumerate()
    {
        let mut unit = stream.bytes[start..end].to_vec();
        if unit.get(4..8) == Some(&[0xf8, 0x72, 0x6f, 0xba]) {
            unit[14] |= 0x10; // Evolution in extra data
        }
        let frame = evolution(&payloads_of(i));
        let bytes = (frame.len() + 3).next_multiple_of(2);
        unit.extend_from_slice(&((bytes / 2) as u16).to_be_bytes());
        unit.extend_from_slice(&(frame.len() as u16).to_be_bytes());
        unit.extend_from_slice(&frame);
        unit.resize(unit.len() + bytes - frame.len() - 2, 0);
        let words = unit.len() as u16 / 2;
        unit[0] = (unit[0] & 0xf0) | words.to_be_bytes()[0];
        unit[1] = words.to_be_bytes()[1];
        result.extend(unit);
    }
    assert_eq!(oadec_truehd::repair_stream(&mut result).1, count);
    result
}

fn damf_pcm(bytes: &[u8], key: &str) -> Vec<i32> {
    damf_pcm_with(bytes, key, &ObjectOptions::default())
}

fn damf_pcm_with(bytes: &[u8], key: &str, options: &ObjectOptions) -> Vec<i32> {
    let dir = std::env::temp_dir().join(format!("object-reader-{key}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let base = dir.join("test");
    let options = ObjectOptions {
        bed_conform: false,
        ..options.clone()
    };
    decode_objects(
        &Source::memory(key, bytes.to_vec()),
        &base,
        &options,
        &mut io::sink(),
    )
    .unwrap();
    let bytes = std::fs::read(base.with_extension("atmos.audio")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut at = 8;
    while &bytes[at..at + 4] != b"data" {
        at += 12 + i64::from_be_bytes(bytes[at + 4..at + 12].try_into().unwrap()) as usize;
    }
    let (samples, remainder) = bytes[at + 16..].as_chunks::<3>();
    assert!(remainder.is_empty());
    samples
        .iter()
        .map(|s| i32::from_be_bytes([if s[0] & 0x80 != 0 { 0xff } else { 0 }, s[0], s[1], s[2]]))
        .collect()
}

#[test]
fn truehd_pcm_and_payload_order_at_both_rates() {
    for (rate, samples, effective) in [(48_000, 40, 12), (96_000, 80, 18)] {
        let bytes = truehd(rate, 21);
        let (end, whole) = read(&bytes, &[4 << 20]);
        for cuts in [&[1][..], &[7, 997, 32, 2]] {
            assert_eq!(read(&bytes, cuts), (end.clone(), whole.clone()));
        }
        let config = whole.configuration.as_ref().unwrap();
        assert_eq!(config.sample_rate, rate);
        assert_eq!(config.block_offset_factor, rate / 48_000);
        // an identity another crate can write down
        assert!(config.columns.contains(&ObjectColumn::Dynamic { index: 0 }));
        assert_eq!(whole.payloads.len(), 21);
        assert_eq!(whole.matches, vec![10; 21]);
        assert_eq!(
            whole.payloads[..3],
            [
                (0, 0, 0, effective),
                (0, 1, 0, effective),
                (2, 0, 2 * samples, 2 * samples + effective)
            ]
        );
        let expected = damf_pcm(&bytes, &rate.to_string());
        assert!(whole.pcm == expected, "{rate} Hz PCM differs from DAMF");
    }
}

#[test]
fn joc_pcm_uses_the_same_pipeline_and_drains_its_last_block() {
    let bytes = carrier::fixture(FIXTURE_512);
    let whole = read(&bytes, &[4 << 20]);
    assert_eq!(whole, read(&bytes, &[1]));
    assert_eq!(whole, read(&bytes, &[511, 7, 3133, 3]));
    let (end, out) = whole;
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    assert_eq!(stats.samples, out.groups.len() as u64 * 1536 - 256);
    assert!(*out.blocks.last().unwrap() < 1536);
    assert_eq!(out.configuration.unwrap().codec, ObjectCodec::Eac3Joc);
    assert!(
        out.pcm == damf_pcm(&bytes, "joc"),
        "JOC PCM differs from DAMF"
    );
}

#[test]
fn joc_preserves_seventy_damaged_initial_frames() {
    let clean = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let groups = carrier::groups(&clean).unwrap();
    let mut core = clean[..groups[0][0].1.frame_bytes].to_vec();
    *core.last_mut().unwrap() ^= 1;
    let bytes = [core.repeat(70), clean.clone()].concat();
    let (ObjectEnd::Complete(stats), out) = read(&bytes, &[343, 8192, 7]) else {
        panic!("a damaged prefix stopped the reader");
    };
    assert_eq!(stats.samples, (70 + groups.len() as u64) * 1536 - 256);
    assert!(out.pcm == damf_pcm(&bytes, "crc-prefix"));
    let columns = out.configuration.as_ref().unwrap().columns.len();
    let first_sound = 70 * 1536 * columns;
    assert!(out.pcm[..first_sound].iter().all(|&sample| sample == 0));
    assert!(out.pcm[first_sound..].iter().any(|&sample| sample != 0));
    assert_eq!(out.payloads[0].2, 70 * 1536);
    assert!(
        out.events.iter().any(|e| {
            e.contains("E-AC-3 CRC failures before a programme could be decoded")
                && e.contains("count: 70")
        }),
        "{:?}",
        &out.events[..out.events.len().min(6)]
    );
}

#[test]
fn joc_gaps_follow_group_order_and_ignore_the_empty_eof_marker() {
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    let first = groups[9][0].0;
    let second = groups[10][0].0;
    let bytes = [
        &clean[..first],
        &[0x55; 333],
        &clean[first..second],
        &[0x55; 211],
        &clean[second..],
    ]
    .concat();
    let clean_out = read(&clean, &[137]).1;
    assert!(
        !clean_out
            .events
            .iter()
            .any(|e| e.starts_with("Finding(Gap"))
    );
    let expected = read(&bytes, &[4 << 20]);
    assert_eq!(expected, read(&bytes, &[1]));
    assert_eq!(expected, read(&bytes, &[771, 19, 2, 8]));
    let (_, out) = expected;
    assert!(out.pcm == damf_pcm(&bytes, "joc-byte-gaps"));
    let gaps: Vec<_> = out
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.starts_with("Finding(Gap"))
        .collect();
    assert_eq!(gaps.len(), 2, "{gaps:?}");
    // The sound dependent frame ahead of the junk bytes stays.
    assert!(out.pcm == clean_out.pcm);
    for ((at, event), (group, offset, bytes)) in gaps
        .into_iter()
        .zip([(9, first, 333), (10, second + 333, 211)])
    {
        assert!(event.contains(&format!("unit: {group},")), "{event}");
        assert!(
            event.contains(&format!("offset: {offset}, bytes: {bytes},")),
            "{event}"
        );
        assert!(out.events[at - 1].starts_with(&format!("pcm {} ", group - 1)));
        assert!(out.events[at + 1].contains(&format!("CarrierCrc {{ unit: {group},")));
    }
}

/// A carrier whose header does not read is one whose checksum fails, but for
/// the bytes, which are told as skipped.
#[test]
fn joc_carriers_whose_header_does_not_read_keep_their_place() {
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    let lost = [10, 14, 15];
    let mut failing = clean.clone();
    let mut damaged = clean.clone();
    for (n, &group) in lost.iter().enumerate() {
        let (at, header) = &groups[group][1];
        failing[at + header.frame_bytes - 1] ^= 1;
        [
            |frame: &mut [u8]| frame[0] = 0,
            |frame: &mut [u8]| frame[2] |= 0xC0,
            |frame: &mut [u8]| frame[..8].fill(0xFF),
        ][n](&mut damaged[*at..]);
    }
    let expected = read(&failing, &[4 << 20]).1;
    let told = read(&damaged, &[4 << 20]);
    assert_eq!(told, read(&damaged, &[1]));
    assert_eq!(told, read(&damaged, &[771, 19, 2, 8]));
    let (ObjectEnd::Complete(stats), out) = told else {
        panic!("a lost carrier stopped the reader");
    };
    assert_eq!(stats.samples, groups.len() as u64 * 1536 - 256);
    assert!(out.pcm == expected.pcm);
    assert!(out.pcm == damf_pcm(&damaged, "joc-lost-headers"));
    // the objects go on from the sound core
    let group = 1536 * out.configuration.as_ref().unwrap().columns.len();
    for lost in lost {
        let rows = &out.pcm[lost * group..][..group];
        assert!(rows.iter().any(|&sample| sample != 0), "group {lost}");
    }
    assert_eq!(out.payloads, expected.payloads);
    let (gaps, rest): (Vec<_>, Vec<_>) = out
        .events
        .iter()
        .partition(|e| e.starts_with("Finding(Gap"));
    assert!(rest.into_iter().eq(&expected.events));
    let skipped: usize = groups[10][1].1.frame_bytes;
    assert_eq!(gaps.len(), lost.len());
    for (gap, group) in gaps.iter().zip(lost) {
        let at = groups[group][1].0;
        assert!(
            gap.contains(&format!("offset: {at}, bytes: {skipped},")),
            "{gap}"
        );
        assert!(gap.contains(&format!("unit: {group},")), "{gap}");
        let told = out.events.iter().position(|e| e == *gap).unwrap();
        let carrier = format!("CarrierCrc {{ unit: {group}, status: Concealed");
        assert!(
            out.events[told + 1].contains(&carrier),
            "{:?}",
            &out.events[told..told + 2]
        );
    }
}

/// The bytes skipped behind a group are none of a frame lost in it.
#[test]
fn joc_bytes_behind_a_group_are_told_apart_from_its_lost_core() {
    // the carriers on cores of E-AC-3: one of AC-3 is not concealed
    let carriers = carrier::fixture(FIXTURE_512);
    let cores = carrier::fixture(FIXTURE_71);
    let of = |stream: &[u8], k: usize| -> Vec<Vec<u8>> {
        let groups = carrier::groups(stream).unwrap();
        groups
            .iter()
            .map(|group| stream[group[k].0..][..group[k].1.frame_bytes].to_vec())
            .collect()
    };
    let (cores, carriers) = (of(&cores, 0), of(&carriers, 1));
    // with the group before the lost core gone, that is a gap of its own
    let mut bytes = Vec::new();
    let mut lost = 0;
    for (i, (core, carrier)) in cores.iter().zip(&carriers).enumerate() {
        if i == 10 {
            lost = bytes.len();
        }
        if i != 9 {
            bytes.extend(core);
            bytes.extend(carrier);
        }
    }
    bytes[lost + 2] |= 0xC0;
    let (_, out) = read(&bytes, &[4 << 20]);
    let gaps = out.events.iter().filter(|e| e.starts_with("Finding(Gap"));
    let gaps: Vec<_> = gaps.collect();
    let ends = [
        format!("bytes: {}, samples: None,", cores[10].len()),
        "bytes: 0, samples: Some(1536),".to_string(),
    ];
    assert_eq!(gaps.len(), 2, "{gaps:?}");
    for (gap, end) in gaps.iter().zip(ends) {
        assert!(gap.contains(&format!("offset: {lost}, {end}")), "{gaps:?}");
    }

    let mut bytes = Vec::new();
    let mut at = Vec::new();
    for (i, (core, carrier)) in cores.iter().zip(&carriers).enumerate() {
        if i == 11 {
            bytes.extend([0x55; 211]);
        }
        at.push(bytes.len());
        bytes.extend(core);
        bytes.extend(carrier);
    }
    bytes[at[10] + 2] |= 0xC0;
    let told = read(&bytes, &[4 << 20]);
    assert_eq!(told, read(&bytes, &[1]));
    let (ObjectEnd::Complete(_), out) = told else {
        panic!("a lost core stopped the reader");
    };
    let gaps: Vec<_> = out
        .events
        .iter()
        .filter(|e| e.starts_with("Finding(Gap"))
        .collect();
    assert_eq!(gaps.len(), 2, "{gaps:?}");
    for (gap, (unit, offset, bytes)) in gaps
        .into_iter()
        .zip([(10, at[10], cores[10].len()), (11, at[11] - 211, 211)])
    {
        assert!(gap.contains(&format!("unit: {unit},")), "{gap}");
        assert!(
            gap.contains(&format!("offset: {offset}, bytes: {bytes},")),
            "{gap}"
        );
    }
}

#[test]
fn joc_missing_dependents_hold_the_matrices_and_continue() {
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    for group in [10, groups.len() - 1] {
        let (dependent, header) = &groups[group][1];
        let bytes = [
            &clean[..*dependent],
            &clean[*dependent + header.frame_bytes..],
        ]
        .concat();
        let (ObjectEnd::Complete(stats), out) = read(&bytes, &[317, 5, 2]) else {
            panic!("a missing dependent stopped the reader");
        };
        assert_eq!(stats.samples, groups.len() as u64 * 1536 - 256);
        assert!(out.pcm == damf_pcm(&bytes, &format!("dependent-{group}")));
        assert!(!out.payloads.iter().any(|p| p.0 == group as u64));
        assert!(out.events.iter().any(|e| e == &format!(
            "Finding(Damaged {{ unit: {group}, count: 1, reason: \"E-AC-3 group did not carry the active channel layout\" }})"
        )));
    }
}

/// A dependent frame that would not decode is in no group: it is said beside
/// the group it belonged to, and the metadata carrier it was does not pass
/// for sound where its checksum failed.
#[test]
fn joc_names_a_dependent_frame_that_would_not_decode() {
    let says = "count: 1, reason: \"E-AC-3 dependent frame could not be decoded\"";
    let clean = carrier::fixture(FIXTURE_512);
    let (at, header) = carrier::groups(&clean).unwrap()[3][1].clone();
    for (policy, crc_holds, status) in [
        (OnCrcError::Decode, false, CarrierCrc::Failed),
        (OnCrcError::Decode, true, CarrierCrc::Valid),
        (OnCrcError::Conceal, false, CarrierCrc::Concealed),
        (OnCrcError::Conceal, true, CarrierCrc::Valid),
    ] {
        let label = format!("{policy:?} {crc_holds}");
        let mut bytes = clean.clone();
        let frame = &mut bytes[at..at + header.frame_bytes];
        frame[header.frame_bytes / 4..header.frame_bytes - 2].fill(0xFF);
        if crc_holds {
            oadec_eac3::repair::fix_crcs(frame).unwrap();
        }
        let mut options = ObjectStreamOptions::default();
        options.on_crc_error = Some(policy);
        let mut out = Capture::default();
        decode_object_reader(&bytes[..], &options, &mut out).unwrap();
        let named: Vec<_> = out.events.iter().filter(|e| e.contains(says)).collect();
        // a withheld frame was not asked to decode
        if status == CarrierCrc::Concealed {
            assert!(named.is_empty(), "{label}: {named:?}");
        } else {
            assert_eq!(named.len(), 1, "{label}: {:?}", out.events);
            assert!(
                named[0].contains("Damaged { unit: 3,"),
                "{label}: {named:?}"
            );
        }
        for &(unit, told) in &out.groups {
            let expected = if unit == 3 { status } else { CarrierCrc::Valid };
            assert_eq!(told, expected, "{label}: group {unit}");
        }
    }
}

/// The core of a group whose carrier would not decode is not the carrier: its
/// own damage is said beside, and does not pass for the carrier's.
#[test]
fn joc_names_the_damage_of_a_core_beside_a_carrier_that_would_not_decode() {
    let clean = carrier::fixture(FIXTURE_512);
    let scene = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    // the same dependent frames behind cores of E-AC-3 without metadata
    let scene = carrier::with_containers(&scene, |_| Some(carrier::emdf_container(&[]))).unwrap();
    let cores = carrier::groups(&scene).unwrap();
    let mut enhanced = Vec::new();
    for (group, core) in carrier::groups(&clean).unwrap().iter().zip(&cores) {
        for (bytes, (at, header)) in [(&scene, &core[0]), (&clean, &group[1])] {
            enhanced.extend_from_slice(&bytes[*at..*at + header.frame_bytes]);
        }
    }
    for (label, stream, policy, sound_crc) in [
        ("AC-3 core", &clean, OnCrcError::Decode, false),
        ("E-AC-3 core", &enhanced, OnCrcError::Decode, false),
        ("E-AC-3 core", &enhanced, OnCrcError::Conceal, false),
        ("E-AC-3 core", &enhanced, OnCrcError::Conceal, true),
    ] {
        let label = format!("{label} {policy:?} {sound_crc}");
        let groups = carrier::groups(stream).unwrap();
        let mut bytes = stream.clone();
        let (at, header) = groups[3][0].clone();
        if sound_crc {
            let frame = &mut bytes[at..at + header.frame_bytes];
            frame[header.frame_bytes / 4..header.frame_bytes - 2].fill(0xFF);
            oadec_eac3::repair::fix_crcs(frame).unwrap();
        } else {
            bytes[at + header.frame_bytes - 1] ^= 1;
        }
        let (at, header) = groups[3][1].clone();
        let frame = &mut bytes[at..at + header.frame_bytes];
        frame[header.frame_bytes / 4..header.frame_bytes - 2].fill(0xFF);
        oadec_eac3::repair::fix_crcs(frame).unwrap();
        let mut options = ObjectStreamOptions::default();
        options.on_crc_error = Some(policy);
        let mut out = Capture::default();
        decode_object_reader(&bytes[..], &options, &mut out).unwrap();
        let said = |reason: &str| {
            let event = format!("Finding(Damaged {{ unit: 3, count: 1, reason: \"{reason}\" }})");
            out.events.iter().filter(|e| **e == event).count()
        };
        let events = out.events.iter().filter(|e| e.contains("unit: 3,"));
        let events: Vec<_> = events.collect();
        assert_eq!(said("damaged E-AC-3 substream"), 1, "{label}: {events:?}");
        let undecoded = "E-AC-3 dependent frame could not be decoded";
        assert_eq!(said(undecoded), 1, "{label}");
        assert_eq!(said("E-AC-3 carrier concealed"), 0, "{label}");
        assert_eq!(out.groups[3], (3, CarrierCrc::Valid), "{label}");
    }
}

#[test]
fn joc_separately_reports_demux_and_sequence_counters() {
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    let (start, dep) = &groups[0][1];
    let dependent = &clean[*start..*start + dep.frame_bytes];
    let at = groups[10][0].0;
    let end = groups[11][0].0;
    let mut bytes = dependent.to_vec();
    bytes.extend_from_slice(&clean[..at]);
    bytes.extend_from_slice(&clean[end..groups[15][0].0]);
    let at = groups[16][0].0;
    bytes.extend_from_slice(&clean[groups[15][0].0..at]);
    let (start, dep) = &groups[15][1];
    bytes.extend_from_slice(&clean[*start..*start + dep.frame_bytes]);
    bytes.extend_from_slice(&clean[at..]);
    let (ObjectEnd::Complete(stats), _) = read(&bytes, &[113]) else {
        panic!("a malformed group stopped the reader");
    };
    assert_eq!(stats.eac3_orphan_dependents, 1);
    assert_eq!(stats.eac3_duplicate_substream_frames, 1);
    assert!(stats.joc_sequence_gaps > 0);
}

#[test]
fn joc_reports_non_carrier_damage_and_unusable_containers() {
    let clean = carrier::fixture(FIXTURE_512);
    let mut reserved = carrier::joc_payloads(&clean)[4].take().unwrap();
    reserved[1] |= 0x10; // joc_ext_config_idx
    let mut bytes = carrier::with_containers(&clean, |group| match group {
        3 => Some(vec![0; 16]),
        4 => Some(carrier::emdf_container(&[(PAYLOAD_ID_JOC, &reserved)])),
        _ => None,
    })
    .unwrap();
    let groups = carrier::groups(&bytes).unwrap();
    let (core, header) = &groups[2][0];
    bytes[core + header.frame_bytes - 1] ^= 1;
    let (ObjectEnd::Complete(_), out) = read(&bytes, &[4096]) else {
        panic!("damage stopped the reader");
    };
    for (unit, reason) in [
        (2, "damaged E-AC-3 substream"),
        (3, "invalid EMDF, OAMD or JOC payload"),
        (4, "invalid EMDF, OAMD or JOC payload"),
    ] {
        assert!(
            out.events.iter().any(|e| e
                == &format!("Finding(Damaged {{ unit: {unit}, count: 1, reason: \"{reason}\" }})")),
            "{:?}",
            out.events
                .iter()
                .filter(|e| e.contains("Damaged"))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn joc_reports_crc_damage_when_the_carrier_cannot_be_identified() {
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    let mut bytes = Vec::new();
    for i in 0..69 {
        let group = if i < 63 { i % 8 } else { i - 55 };
        bytes.extend_from_slice(&clean[groups[group][0].0..groups[group + 1][0].0]);
        if i < 63 {
            *bytes.last_mut().unwrap() ^= 1;
        }
    }
    let (ObjectEnd::Complete(stats), out) = read(&bytes, &[503, 8, 391]) else {
        panic!("unresolved dependent CRC stopped the reader");
    };
    assert_eq!(stats.samples, 69 * 1536 - 256);
    assert_eq!(stats.errors, 63);
    assert!(
        out.events
            .iter()
            .any(|e| e.contains("E-AC-3 CRC failure without a substream identity"))
    );
    assert!(out.payloads.iter().all(|p| p.0 >= 63));
    assert!(out.pcm == damf_pcm(&bytes, "crc-carrier"));
}

#[test]
fn joc_flushes_the_old_configuration_before_stopping() {
    let bytes = carrier::fixture(FIXTURE_512);
    let joc = carrier::joc_payloads(&bytes);
    let changed = payload(1);
    let bytes = carrier::with_containers(&bytes, |group| {
        (group == 3).then(|| {
            carrier::emdf_container(&[
                (PAYLOAD_ID_OAMD, &changed),
                (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
            ])
        })
    })
    .unwrap();
    let (end, out) = read(&bytes, &[137]);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!(change.unit, 3);
    assert_eq!(change.reason, ObjectStopReason::Columns);
    assert_eq!(stats.samples, 3 * 1536 - 256);
    assert!(*out.blocks.last().unwrap() < 1536);
    assert!(out.payloads.iter().all(|p| p.0 < 3));
}

/// The silence left out before a group is told behind the samples of the group
/// before it, also where the group ends the objects.
#[test]
fn r21_p1_silence_left_out_is_told_in_its_place() {
    let scene = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let sound = |n: usize| &scene[n * 1792..][..1792];
    let short = [&scene[..2], &[scene[2] & !7, 3], &scene[4..6], &[0, 0]].concat();
    let channels = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3");
    let header = oadec_eac3::FrameHeader::parse(&channels).unwrap();
    let start = [sound(0), sound(1), &short.repeat(306)].concat();
    // 4.002 seconds and 128 samples for each of the frames; the last is left out
    let kept = (192_096 + 306 * 128) / 1536;
    for (next, ends) in [(sound(2), false), (&channels[..header.frame_bytes], true)] {
        let bytes = [&start[..], next].concat();
        let (end, out) = read(&bytes, &[4096]);
        let (stats, unit) = match &end {
            ObjectEnd::Complete(stats) => (stats, None),
            ObjectEnd::Stopped { stats, change, .. } => (stats, Some(change.unit)),
            _ => panic!("{end:?}"),
        };
        assert_eq!(unit, ends.then_some(2 + kept), "{end:?}");
        let groups = 2 + kept + u64::from(!ends);
        assert_eq!(stats.samples, groups * 1536 - 256);
        // of each frame that it is damaged, and the samples left out
        assert_eq!(out.errors, stats.errors);
        assert!(out.errors > (306 - kept) * 1536, "{}", out.errors);
    }
    // the last one is left out where another sampling frequency begins
    let other = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-32000.ec3");
    let (end, out) = read(&[&start[..], &other].concat(), &[4096]);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!(change.reason, ObjectStopReason::SampleRate);
    assert_eq!(stats.samples, (2 + kept) * 1536 - 256);
    assert!(out.errors > (306 - kept) * 1536, "{}", out.errors);

    // before the first object the reader goes on at the other frequency: what
    // was left out before it is told once, and not of the decoder behind it
    let first = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-48000.ec3");
    let header = oadec_eac3::FrameHeader::parse(&first).unwrap();
    let first = &first[..header.frame_bytes];
    let short = [&first[..2], &[first[2] & !7, 3], &first[4..6], &[0, 0]].concat();
    // behind silence the reader waits for the first object
    let bytes = [&short[..], first, &short.repeat(306), first, &other].concat();
    let options = ObjectStreamOptions::default();
    let mut out = Capture::default();
    let end = decode_object_reader(&bytes[..], &options, &mut out);
    assert!(matches!(end, Err(ObjectError::NoObjects)), "{end:?}");
    assert!(out.errors > (306 - kept) * 1536, "{}", out.errors);
}

/// A frame carries one JOC payload (TS 103 420, table 55). Where it carries
/// two, the objects are those of the first, as `emdf.payload_frequency` says.
#[test]
fn the_first_of_two_joc_payloads_makes_the_objects() {
    let bytes = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let own = carrier::joc_payloads(&bytes)[0].clone().unwrap();
    let own = oadec_emdf::joc::JocHeader::parse(&own).unwrap();
    // payloads small enough for a frame to carry two: one gain in one band
    let of_gain = |gain: f64, g: usize| {
        let row = |k: usize| {
            let input = |ch| {
                if ch == k % own.num_channels {
                    gain
                } else {
                    0.0
                }
            };
            (0..own.num_channels).map(input).collect()
        };
        let gains: Vec<Vec<f64>> = (0..own.num_objects).map(row).collect();
        write_joc(&PayloadSpec::dense_static(
            own.dmx_config,
            &gains,
            Quant::Coarse,
            0,
            g as u16,
        ))
    };
    let oamd = payload(own.num_objects);
    let with = |of: &dyn Fn(usize) -> Vec<Vec<u8>>| {
        carrier::with_containers(&bytes, |g| {
            let of = of(g);
            let mut all = vec![(PAYLOAD_ID_OAMD, &oamd[..])];
            all.extend(of.iter().map(|p| (PAYLOAD_ID_JOC, &p[..])));
            Some(carrier::emdf_container(&all))
        })
        .unwrap()
    };
    let (plain, louder) = (|g| of_gain(0.5, g), |g| of_gain(1.0, g));
    let (a, b) = (with(&|g| vec![plain(g)]), with(&|g| vec![louder(g)]));
    let (ab, ba) = (
        with(&|g| vec![plain(g), louder(g)]),
        with(&|g| vec![louder(g), plain(g)]),
    );
    // the second one reserved in one frame: every way to read the stream uses
    // the first and calls the other a fault
    let reserved = with(&|g| {
        let mut second = louder(g);
        if g == 3 {
            // joc_ext_config_idx, the three bits from the tenth
            second[1] = second[1] & !0x70 | 5 << 4;
        }
        vec![plain(g), second]
    });
    for (bytes, clean) in [(&ab, true), (&reserved, false)] {
        let source = || Source::memory("two", bytes.clone());
        let verified = verify(&source(), &VerifyOptions::default()).unwrap();
        let mut reserved = 0;
        verified.visit_diagnostics(|rule, _, _| {
            reserved += u64::from(rule == "joc.reserved_ext_config");
        });
        assert_eq!(reserved, u64::from(!clean));
        let (end, _) = read(bytes, &[4096]);
        let ObjectEnd::Complete(stats) = end else {
            panic!("{end:?}")
        };
        assert_eq!(stats.errors, u64::from(!clean));
        let dir = std::env::temp_dir().join(format!("two-joc-{clean}-{}", std::process::id()));
        let written = decode_objects(
            &source(),
            &dir.join("two"),
            &ObjectOptions::default(),
            &mut io::sink(),
        )
        .unwrap();
        let findings = written.findings().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(findings.is_clean(), clean, "{findings:?}");
        assert_eq!(
            findings.first(),
            (!clean).then_some(
                "frame 3: joc_ext_config_idx 5 is reserved; the first JOC payload of the frame \
                 is used"
            )
        );
    }
    let [a, b, ab, ba, reserved] =
        [a, b, ab, ba, reserved].map(|bytes| read(&bytes, &[4096]).1.pcm);
    assert!(!a.is_empty() && a != b);
    assert!(ab == a && ba == b && reserved == a);
}

/// The object stream of a JOC programme whose sampling frequency changes ends
/// there, with what the frames before the change alone give. The change is
/// said by a frame whose checksum holds: a damaged one that says another rate
/// ends nothing.
#[test]
fn joc_ends_where_the_sampling_frequency_changes() {
    let whole = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let groups = carrier::groups(&whole).unwrap();
    let half = groups.len() / 2;
    let start = groups[half][0].0;
    let saying_44100 = |frames: &[Vec<(usize, oadec_eac3::FrameHeader)>], sound: bool| {
        let mut bytes = whole.clone();
        for (at, header) in frames.iter().flatten() {
            let frame = &mut bytes[*at..at + header.frame_bytes];
            frame[4] |= 0x40;
            if sound {
                oadec_eac3::repair::fix_crcs(frame).unwrap();
            }
        }
        bytes
    };
    let ObjectEnd::Complete(before) = read(&whole[..start], &[4096]).0 else {
        panic!("the first half ends")
    };
    let (_, want) = read(&whole[..start], &[4096]);
    let (end, out) = read(&saying_44100(&groups[half..], true), &[4096]);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!(change.reason, ObjectStopReason::SampleRate);
    assert_eq!(change.unit, half as u64);
    assert_eq!(stats.samples, before.samples);
    assert!(out.pcm == want.pcm);
    assert_eq!(out.payloads, want.payloads);

    let sound = read(&whole, &[4096]).1;
    let (end, out) = read(&saying_44100(&groups[half..=half], false), &[4096]);
    assert!(matches!(end, ObjectEnd::Complete(_)), "{end:?}");
    assert_eq!(out.pcm.len(), sound.pcm.len());

    // a first frame that is decoded although it is damaged opens the stream
    // at its rate, and what follows at another is not of it
    let mut options = ObjectStreamOptions::default();
    options.on_crc_error = Some(OnCrcError::Decode);
    let mut bytes = saying_44100(&groups[1..], true);
    let second = groups[1][0].0;
    bytes[second - 1] ^= 1;
    let (_, want) = read_with(&bytes[..second], &[4096], &options);
    for chunks in [&[4096][..], &[17]] {
        let (end, out) = read_with(&bytes, chunks, &options);
        let ObjectEnd::Stopped { change, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(change.reason, ObjectStopReason::SampleRate);
        assert_eq!((change.unit, change.offset), (1, second as u64));
        assert!(!out.pcm.is_empty() && out.pcm == want.pcm);
    }
}

/// The objects as samples in memory end at the change too.
#[test]
fn joc_pcm_ends_where_the_sampling_frequency_changes() {
    use oadec_engine::{damf::Options, eac3_objects::joc_pcm};
    let whole = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let groups = carrier::groups(&whole).unwrap();
    let start = groups[groups.len() / 2][0].0;
    let mut bytes = whole.clone();
    for (at, header) in groups[groups.len() / 2..].iter().flatten() {
        let frame = &mut bytes[*at..at + header.frame_bytes];
        frame[4] |= 0x40;
        oadec_eac3::repair::fix_crcs(frame).unwrap();
    }
    let of = |bytes: Vec<u8>| {
        joc_pcm(&Source::memory("rate", bytes), &Options::default()).expect("the objects decode")
    };
    let (got, want) = (of(bytes.clone()), of(whole[..start].to_vec()));
    assert_eq!(got.rate, 48_000);
    assert!(got.objects == want.objects && got.core == want.core);

    // and behind a first frame decoded although it is damaged
    for (at, header) in groups[1..groups.len() / 2].iter().flatten() {
        let frame = &mut bytes[*at..at + header.frame_bytes];
        frame[4] |= 0x40;
        oadec_eac3::repair::fix_crcs(frame).unwrap();
    }
    let second = groups[1][0].0;
    bytes[second - 1] ^= 1;
    let mut options = Options::default();
    options.joc.on_crc_error = Some(OnCrcError::Decode);
    let of = |bytes: &[u8]| {
        joc_pcm(&Source::memory("rate", bytes.to_vec()), &options).expect("the objects decode")
    };
    let (got, want) = (of(&bytes), of(&bytes[..second]));
    assert_eq!(got.rate, 48_000);
    assert!(got.objects == want.objects && got.core == want.core);
}

/// The channels pushed in pieces of any size: under every policy the output
/// has one sampling frequency, or a new one it is told of, whichever frame
/// says it, a sound one or the first.
#[test]
fn pushed_in_pieces_a_stream_ends_where_the_sampling_frequency_changes() {
    #[derive(Default)]
    struct Parts(Vec<(u32, Vec<u8>)>);
    impl StreamSink for Parts {
        fn event(&mut self, event: &StreamEvent) -> SinkOf {
            match event {
                StreamEvent::Opened { rate, .. }
                | StreamEvent::ConfigChange {
                    new: Some(_),
                    new_rate: Some(rate),
                    ..
                } => self.0.push((*rate, Vec::new())),
                _ => {}
            }
            Ok(())
        }
        fn pcm(&mut self, frame: PcmFrame<'_>) -> SinkOf {
            let part = self.0.last_mut().expect("opened");
            part.1.extend_from_slice(frame.bytes);
            Ok(())
        }
    }
    let decode = |bytes: &[u8], piece: usize, policy: LayoutChange| {
        let mut options = StreamOptions::new("pushed");
        options.pcm.on_crc_error = Some(OnCrcError::Decode);
        options.on_layout_change = Some(policy);
        let mut decoder = StreamDecoder::new(options);
        let mut parts = Parts::default();
        for piece in bytes.chunks(piece) {
            decoder.push(piece, &mut parts).unwrap();
        }
        decoder.finish(&mut parts).unwrap();
        parts.0
    };
    let fixture =
        |rate: u32| carrier::fixture(&format!("../oadec-eac3/tests/fixtures/eac3-20-{rate}.ec3"));
    let (a, b) = (fixture(48_000), fixture(32_000));
    let second = carrier::groups(&a).unwrap()[1][0].0;
    let mut first = a[..second].to_vec();
    *first.last_mut().unwrap() ^= 1;
    for before in [&a, &first] {
        let stream = [&before[..], &b].concat();
        let [one, two] = [before, &b].map(|s| decode(s, 4096, LayoutChange::Stop).remove(0));
        assert_eq!((one.0, two.0), (48_000, 32_000));
        for piece in [17, 1000, stream.len()] {
            for policy in [LayoutChange::Stop, LayoutChange::Fixed] {
                assert!(decode(&stream, piece, policy) == [one.clone()], "{piece}");
            }
            let split = decode(&stream, piece, LayoutChange::Split);
            assert!(split == [one.clone(), two.clone()], "{piece}");
        }
    }
}

#[test]
fn incorrectly_sized_oamd_is_delivered_with_its_validity_flag() {
    let bytes = carrier::fixture(FIXTURE_512);
    let joc = carrier::joc_payloads(&bytes);
    let header = oadec_emdf::joc::JocHeader::parse(joc[0].as_ref().unwrap()).unwrap();
    let whole = payload(header.num_objects);
    // the size is no error; another programme is one, whatever the size, as in
    // an object decode
    for (objects, errors) in [(header.num_objects, 0), (1, 1)] {
        let mut spec = payload_spec(objects);
        let actual_size = spec.write().unwrap().len();
        spec.elements[0].size = ElementSize::Bytes(16);
        let mut partial = spec.write().unwrap();
        partial.truncate(actual_size);
        let bytes = carrier::with_containers(&bytes, |group| {
            Some(carrier::emdf_container(&[
                (PAYLOAD_ID_OAMD, if group == 2 { &partial } else { &whole }),
                (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
            ]))
        })
        .unwrap();
        let (end, out) = read(&bytes, &[873]);
        let ObjectEnd::Complete(stats) = end else {
            panic!("{end:?}")
        };
        assert_eq!(stats.errors, errors);
        let decoded = render::written(&format!("size-{objects}"), &bytes, &Default::default());
        assert_eq!(decoded.1, errors);
        assert!(
            !out.events
                .iter()
                .any(|e| e.contains("incomplete OAMD payload"))
        );
        assert!(out.events.iter().any(|e| e.contains("size_ok: false")));
        assert!(out.payloads.iter().any(|p| p.0 > 2));
    }
}

#[test]
fn dependent_metadata_is_ordered_and_a_concealed_carrier_emits_no_payload() {
    let bytes = carrier::fixture(FIXTURE_512);
    let joc = carrier::joc_payloads(&bytes);
    let header = oadec_emdf::joc::JocHeader::parse(joc[0].as_ref().unwrap()).unwrap();
    let oamd = payload(header.num_objects);
    let mut bytes = carrier::with_containers(&bytes, |group| {
        (group <= 1).then(|| {
            carrier::emdf_container(&[
                (PAYLOAD_ID_OAMD, &oamd),
                (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
                (PAYLOAD_ID_OAMD, &oamd),
            ])
        })
    })
    .unwrap();
    let (_, clean) = read(&bytes, &[4 << 20]);
    assert_eq!(
        clean.payloads[..4],
        [
            (0, 0, 0, 7),
            (0, 1, 0, 7),
            (1, 0, 1536, 1543),
            (1, 1, 1536, 1543)
        ]
    );

    let mut n = 0;
    let mut at = 0;
    while at < bytes.len() {
        let h = oadec_eac3::FrameHeader::parse(&bytes[at..]).unwrap();
        at += h.frame_bytes;
        if h.stream_type == oadec_eac3::StreamType::Dependent {
            n += 1;
            if n == 2 {
                bytes[at - 1] ^= 1;
                break;
            }
        }
    }
    assert_eq!(n, 2);
    let mut out = Capture::default();
    let mut options = ObjectStreamOptions::default();
    options.on_crc_error = Some(OnCrcError::Conceal);
    decode_object_reader(&bytes[..], &options, &mut out).unwrap();
    assert_eq!(out.groups[1], (1, CarrierCrc::Concealed));
    assert!(out.payloads.iter().all(|p| p.0 != 1));

    let mut out = Capture::default();
    options.on_crc_error = Some(OnCrcError::Decode);
    decode_object_reader(&bytes[..], &options, &mut out).unwrap();
    assert_eq!(out.groups[1], (1, CarrierCrc::Failed));
    assert_eq!(out.payloads.iter().filter(|p| p.0 == 1).count(), 2);
}

#[test]
fn a_rate_change_returns_a_partial_result() {
    let first = truehd(48_000, 12);
    let second = truehd(96_000, 12);
    let (end, out) = read(&[first, second].concat(), &[4 << 20]);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!((stats.samples, change.unit), (480, 12));
    assert_eq!(change.reason, ObjectStopReason::SampleRate);
    assert_eq!(out.pcm.len(), 480 * 10);
    assert!(out.events.last().unwrap().contains("ConfigChange"));
}

#[test]
fn a_late_unit_is_reported_before_the_rate_change() {
    let mut before = truehd(48_000, 12);
    let mut at = 0;
    loop {
        let words = u16::from_be_bytes([before[at], before[at + 1]]) & 0x0fff;
        let next = at + usize::from(words) * 2;
        if next == before.len() {
            break;
        }
        at = next;
    }
    let timing = u16::from_be_bytes([before[at + 2], before[at + 3]]).wrapping_add(120);
    before[at + 2..at + 4].copy_from_slice(&timing.to_be_bytes());
    oadec_truehd::repair_stream(&mut before);
    let (end, out) = read(&[before, truehd(96_000, 12)].concat(), &[23, 841]);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!((stats.samples, change.unit), (480, 12));
    let last = &out.events[out.events.len() - 2..];
    assert!(
        last[0].contains("MissedOutput { first_sample: 480, shortfall: TimingShortfall { unit: 11"),
        "{last:?}"
    );
    assert!(last[1].contains("ConfigChange"), "{last:?}");
}

#[test]
fn duplicate_and_gap_keep_the_delivered_sample_axis() {
    let bytes = truehd(48_000, 144);
    let mut uncut = &bytes[..];
    let mut units = Vec::new();
    while uncut.len() >= 2 {
        let words = u16::from_be_bytes([uncut[0], uncut[1]]) & 0x0fff;
        let (unit, rest) = uncut.split_at(usize::from(words) * 2);
        units.push(unit.to_vec());
        uncut = rest;
    }
    assert_eq!(units.len(), 144);
    let is_major = |u: &[u8]| u[4..8] == [0xf8, 0x72, 0x6f, 0xba];
    let repeat = (1..24)
        .find(|&i| is_major(&units[i]) && i % 3 != 1)
        .unwrap();
    let splice = (104..128).find(|&i| is_major(&units[i])).unwrap();
    let mut repair = oadec_truehd::Repairer::new();
    let mut cut = units[..=repeat].concat();
    cut.extend_from_slice(&units[repeat]);
    for mut unit in units[splice..].iter().cloned() {
        let timing = u16::from_be_bytes([unit[2], unit[3]]).wrapping_sub(200);
        unit[2..4].copy_from_slice(&timing.to_be_bytes());
        cut.extend_from_slice(&unit);
    }
    let mut at = 0;
    while at < cut.len() {
        let size = usize::from(u16::from_be_bytes([cut[at], cut[at + 1]]) & 0x0fff) * 2;
        repair.repair(&mut cut[at..at + size]);
        at += size;
    }

    let (end, out) = read(&cut, &[1, 45, 778]);
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    let before = ((repeat + 1) * 40) as u64;
    assert!(out.events.iter().any(|e| e.contains(&format!(
        "Duplicate {{ unit: {}, first_sample: {before}",
        repeat + 1,
    ))));
    assert!(out.events.iter().any(|e| e.contains(&format!(
        "Branch {{ unit: {}, first_sample: {before}",
        repeat + 2,
    ))));
    assert!(out.events.iter().any(|e| e.contains(&format!(
        "Gap {{ unit: {}, first_sample: {before}",
        repeat + 2,
    ))));
    assert_eq!(stats.samples, before + ((units.len() - splice) * 40) as u64);
    assert!(out.payloads.iter().any(|p| p.0 == repeat as u64));
    assert!(out.payloads.iter().all(|p| p.0 != repeat as u64 + 1));
}

#[test]
fn truehd_conceals_a_first_unit_without_a_restart() {
    let mut bytes = truehd(48_000, 32);
    let (unit, cfg) = oadec_truehd::AccessUnit::parse(&bytes, None).unwrap();
    let at = unit.segment_range(3).start;
    bytes[at] ^= 0x20; // change the restart sync word without touching framing
    let mut decoder = oadec_truehd::Decoder::new(unit.major_sync.as_ref().unwrap(), 3).unwrap();
    let following = decoder
        .decode_following(&bytes[..unit.header.length_bytes()])
        .unwrap();
    assert!(
        following.decoded.concealed && following.decoded.channels == 1,
        "concealed: {}, width: {}, fault: {:?}",
        following.decoded.concealed,
        following.decoded.channels,
        following.fault
    );

    let (ObjectEnd::Complete(stats), out) = read(&bytes, &[4096, 8, 1]) else {
        panic!("concealment stopped the reader");
    };
    assert_eq!(cfg.sampling_frequency, 48_000);
    assert_eq!(stats.samples, 32 * 40);
    assert!(out.pcm[..40 * 10].iter().all(|&sample| sample == 0));
    assert!(out.pcm[40 * 10..].iter().any(|&sample| sample != 0));
    assert!(
        out.events.iter().any(|e| e
            == "Finding(Damaged { unit: 0, count: 1, reason: \"TrueHD access unit concealed\" })")
    );
    assert!(out.pcm == damf_pcm(&bytes, "thd-restart"));
}

#[test]
fn truehd_reports_missed_output_at_restart_and_end() {
    let mut bytes = truehd(48_000, 21);
    let mut at = 0;
    for i in 0..21 {
        let header = oadec_truehd::AuHeader::parse(&bytes[at..]).unwrap();
        if i == 5 || i == 20 {
            let adjusted = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]).wrapping_add(120);
            bytes[at + 2..at + 4].copy_from_slice(&adjusted.to_be_bytes());
        }
        at += header.length_bytes();
    }
    oadec_truehd::repair_stream(&mut bytes);
    let (_, out) = read(&bytes, &[19, 231]);
    let missed: Vec<_> = out
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.starts_with("Finding(MissedOutput"))
        .collect();
    assert_eq!(missed.len(), 2, "{missed:?}");
    assert!(missed[0].1.contains("TimingShortfall { unit: 5,"));
    assert!(missed[0].0 < out.events.len() - 2);
    assert!(
        missed[1]
            .1
            .contains("first_sample: 840, shortfall: TimingShortfall { unit: 20,")
    );
    assert_eq!(missed[1].0, out.events.len() - 1);
}

#[test]
fn truehd_names_a_final_skipped_byte_range() {
    let mut bytes = truehd(48_000, 21);
    let start = bytes.len();
    bytes.extend_from_slice(&[0; 777]);
    let (_, out) = read(&bytes, &[1, 53]);
    assert!(
        out.events.iter().any(|e| e.starts_with(&format!(
            "Finding(Gap {{ unit: 21, first_sample: 840, offset: {start}, bytes: "
        ))),
        "{:?}",
        &out.events[out.events.len() - 5..]
    );
}

#[test]
fn truehd_names_an_internal_byte_gap_on_the_following_unit() {
    let bytes = truehd(48_000, 32);
    let mut at = 0;
    let mut index = 0;
    loop {
        let size = oadec_truehd::AuHeader::parse(&bytes[at..])
            .unwrap()
            .length_bytes();
        at += size;
        index += 1;
        if bytes[at + 4..at + 8] == [0xf8, 0x72, 0x6f, 0xba] {
            break;
        }
    }
    let bytes = [&bytes[..at], &[0; 777], &bytes[at..]].concat();
    let (_, out) = read(&bytes, &[1, 53]);
    let first = index * 40;
    let gap =
        format!("Finding(Gap {{ unit: {index}, first_sample: {first}, offset: {at}, bytes: 777,");
    let event = out.events.iter().position(|e| e.starts_with(&gap)).unwrap();
    let pcm = out
        .events
        .iter()
        .position(|e| e == &format!("pcm {index} {first}"))
        .unwrap();
    assert!(event < pcm);
}

#[test]
fn truehd_rejects_a_real_pcm_width_mismatch() {
    for (declared, damage_restart) in [(9, false), (17, true)] {
        let mut bytes = truehd_with_layout(48_000, 21, declared);
        if damage_restart {
            let (unit, _) = oadec_truehd::AccessUnit::parse(&bytes, None).unwrap();
            bytes[unit.segment_range(3).start] ^= 0x20;
        }
        let mut out = Capture::default();
        let result = decode_object_reader(&bytes[..], &ObjectStreamOptions::default(), &mut out);
        assert!(
            matches!(result, Err(ObjectError::ColumnMismatch)),
            "{result:?}"
        );
        assert!(out.configuration.is_none());
    }
}

#[test]
fn truehd_damaged_evolution_cannot_change_columns() {
    let clean = truehd(48_000, 21);
    let mut bytes = clean.clone();
    let mut end = 0;
    for _ in 0..4 {
        end += oadec_truehd::AuHeader::parse(&bytes[end..])
            .unwrap()
            .length_bytes();
    }
    // A bit in the second OAMD payload changes its column assignment but
    // leaves it parseable. The Evolution parity byte still describes the
    // original payload.
    bytes[end - 23] ^= 8;
    let (end, out) = read(&bytes, &[137, 4096, 1]);
    assert!(matches!(end, ObjectEnd::Complete(_)), "{end:?}");
    assert!(out.pcm == read(&clean, &[4096]).1.pcm);
    assert!(
        out.payloads
            .iter()
            .zip(out.matches)
            .any(|(p, count)| p.0 == 3 && count < 10)
    );
    assert!(out.events.iter().any(|e| e.contains(
        "Finding(Damaged { unit: 3, count: 1, reason: \"invalid TrueHD OAMD or Evolution container\""
    )));
}

/// Where the first payload is one of those, the sound ones behind it are the
/// programme: it alone is told.
#[test]
fn r22_p2_a_damaged_first_payload_of_other_columns_shuts_none_out() {
    let clean = truehd(48_000, 21);
    let mut bytes = clean.clone();
    let first = oadec_truehd::AuHeader::parse(&bytes).unwrap();
    bytes[first.length_bytes() - 23] ^= 8;
    let (end, out) = read(&bytes, &[137, 4096, 1]);
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    assert!(out.matches[0] < 10 && out.matches[1..].iter().all(|&n| n == 10));
    let told: Vec<_> = (out.events.iter())
        .filter(|e| e.contains("Damaged"))
        .collect();
    assert!(
        told.iter().all(|e| e.contains("unit: 0, count: 1,")),
        "{told:?}"
    );
    assert_eq!((told.len(), stats.errors), (2, 2), "{told:?}");
}

#[test]
fn delivers_pcm_to_a_live_receiver_before_eof_and_stops_on_sink_error() {
    struct Live<'a> {
        bytes: &'a [u8],
        reads: &'a Cell<usize>,
    }
    impl Read for Live<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            assert!(!self.bytes.is_empty(), "the source has not closed");
            assert!(buf.len() <= 64 << 10, "the reader bounds its input chunks");
            let n = buf.len().min(4096);
            self.bytes.read(&mut buf[..n])
        }
    }

    struct Reject<'a> {
        reads: &'a Cell<usize>,
        rejected: bool,
    }
    impl ObjectSink for Reject<'_> {
        fn on_event(&mut self, e: ObjectEvent<'_>) -> SinkResult {
            assert!(!self.rejected, "a callback followed the error");
            if matches!(e, ObjectEvent::Pcm(_)) {
                assert!(self.reads.get() > 0);
                self.rejected = true;
                anyhow::bail!("receiver closed");
            }
            Ok(())
        }
    }

    let joc = carrier::fixture(FIXTURE_512);
    for bytes in [joc.repeat(10), truehd(48_000, 640)] {
        let reads = Cell::new(0);
        let mut out = Reject {
            reads: &reads,
            rejected: false,
        };
        let result = decode_object_reader(
            Live {
                bytes: &bytes,
                reads: &reads,
            },
            &ObjectStreamOptions::default(),
            &mut out,
        );
        assert!(matches!(result, Err(ObjectError::Sink(_))), "{result:?}");
        assert!(out.rejected);
    }
}

#[test]
fn empty_and_cut_input_and_reader_error() {
    let opts = ObjectStreamOptions::default();
    let mut out = Capture::default();
    assert!(matches!(
        decode_object_reader(&[][..], &opts, &mut out),
        Err(ObjectError::NoObjects)
    ));
    let mut cut = truehd(48_000, 21);
    cut.truncate(cut.len() - 10);
    let (end, capture) = read(&cut, &[1]);
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    assert_eq!(stats.samples, 20 * 40);
    assert!(stats.errors > 0);
    assert!(!capture.pcm.is_empty());

    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("reader failed"))
        }
    }
    assert!(matches!(
        decode_object_reader(Broken, &opts, &mut out),
        Err(ObjectError::Io(_))
    ));
}

/// The calls come on the caller's thread, one at a time, and the reader is
/// asked for more only between them.
#[test]
fn the_sink_is_called_on_the_callers_thread_between_two_reads() {
    struct Between<'a> {
        bytes: &'a [u8],
        called: &'a Cell<bool>,
        reads: &'a Cell<usize>,
        thread: std::thread::ThreadId,
    }
    impl Read for Between<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(!self.called.get(), "a read during a call");
            assert_eq!(std::thread::current().id(), self.thread);
            self.reads.set(self.reads.get() + 1);
            let n = buf.len().min(4096);
            self.bytes.read(&mut buf[..n])
        }
    }
    struct Called<'a> {
        called: &'a Cell<bool>,
        reads: &'a Cell<usize>,
        thread: std::thread::ThreadId,
        after: Vec<usize>,
    }
    impl ObjectSink for Called<'_> {
        fn on_event(&mut self, _: ObjectEvent<'_>) -> SinkResult {
            assert!(!self.called.replace(true), "a call during a call");
            assert_eq!(std::thread::current().id(), self.thread);
            self.after.push(self.reads.get());
            self.called.set(false);
            Ok(())
        }
    }
    let thread = std::thread::current().id();
    // longer than what is read before the codec is chosen
    for bytes in [carrier::fixture(FIXTURE_512).repeat(4), truehd(48_000, 200)] {
        let (called, reads) = (Cell::new(false), Cell::new(0));
        let mut sink = Called {
            called: &called,
            reads: &reads,
            thread,
            after: Vec::new(),
        };
        let reader = Between {
            bytes: &bytes,
            called: &called,
            reads: &reads,
            thread,
        };
        decode_object_reader(reader, &ObjectStreamOptions::default(), &mut sink).unwrap();
        // nothing is saved up for the end
        sink.after.dedup();
        assert!(sink.after.len() > 5, "{:?}", sink.after);
    }
}

/// Whatever kind of event the sink refuses, the first of it or the last, it is
/// the last call, and the error is the sink's own, whatever its type.
#[test]
fn no_call_follows_the_error_of_a_sink_at_any_kind_of_event() {
    #[derive(Default)]
    struct Refuse {
        at: Option<usize>,
        kinds: Vec<String>,
    }
    impl ObjectSink for Refuse {
        fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
            let words = format!("{event:?}");
            // `Metadata`, or of a finding `Finding(Gap`
            let kind = words.split([' ', '{']).next().unwrap();
            let kind = if kind.starts_with("Finding") {
                kind
            } else {
                kind.split('(').next().unwrap()
            };
            self.kinds.push(kind.to_owned());
            if self.at == Some(self.kinds.len()) {
                return Err(io::Error::other("the receiver is full").into());
            }
            Ok(())
        }
    }
    let joc_changes = [
        &carrier::fixture(FIXTURE_512)[..],
        &fixture_of_other_objects(),
    ]
    .concat();
    let rate_changes = [truehd(48_000, 9), truehd(96_000, 9)].concat();
    let options = ObjectStreamOptions::default();
    for (bytes, finding) in [
        (joc_changes, "Finding(CarrierCrc"),
        (rate_changes, "Finding(ConfigChange(ObjectStop"),
    ] {
        let mut whole = Refuse::default();
        let end = decode_object_reader(&bytes[..], &options, &mut whole);
        assert!(matches!(end, Ok(ObjectEnd::Stopped { .. })), "{end:?}");
        let kinds = whole.kinds;
        for kind in ["Opened", finding, "Metadata", "Pcm"] {
            let first = kinds.iter().position(|k| k == kind);
            let last = kinds.iter().rposition(|k| k == kind);
            for at in [first, last] {
                let at = at.unwrap_or_else(|| panic!("no {kind} in {kinds:?}")) + 1;
                let mut sink = Refuse {
                    at: Some(at),
                    ..Refuse::default()
                };
                let result = decode_object_reader(&bytes[..], &options, &mut sink);
                assert_eq!(sink.kinds, kinds[..at], "{kind}");
                let Err(ObjectError::Sink(e)) = result else {
                    panic!("{kind}: {result:?}")
                };
                assert!(e.is::<io::Error>(), "{e:?}");
            }
        }
    }
}

/// A JOC stream whose columns are not those of [`FIXTURE_512`].
fn fixture_of_other_objects() -> Vec<u8> {
    carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3")
}

/// Where the reader fails, what came before it stands as the whole stream has
/// it, and what the decoder still holds is not delivered.
#[test]
fn an_error_of_the_reader_ends_the_delivery_where_it_is() {
    struct Fails<'a>(&'a [u8]);
    impl Read for Fails<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::other("the line is down"));
            }
            let n = buf.len().min(511);
            self.0.read(&mut buf[..n])
        }
    }
    // cut behind what is read before the codec is chosen
    for bytes in [carrier::fixture(FIXTURE_512).repeat(4), truehd(48_000, 200)] {
        let whole = read(&bytes, &[4096]).1;
        assert!(bytes.len() > 100 << 10, "{}", bytes.len());
        let half = &bytes[..90 << 10];
        let mut out = Capture::default();
        let end = decode_object_reader(Fails(half), &ObjectStreamOptions::default(), &mut out);
        assert!(
            matches!(&end, Err(ObjectError::Io(e)) if e.to_string().contains("the line is down")),
            "{end:?}"
        );
        assert!(!out.events.is_empty() && out.events.len() < whole.events.len());
        assert_eq!(out.events, whole.events[..out.events.len()]);
        assert!(out.pcm == whole.pcm[..out.pcm.len()]);
        // the end of a stream cut there has the rows the decoder holds
        let cut = read(half, &[4096]).1;
        assert!(cut.pcm.len() >= out.pcm.len());
        if whole.configuration.unwrap().codec == ObjectCodec::Eac3Joc {
            assert!(cut.pcm.len() > out.pcm.len());
        }
    }
}

/// The place of a payload has its container offset in it, and with the factor
/// of the configuration a receiver finds the blocks and the ramps on the PCM
/// from the fields alone, where the timeline of the decode to files has them.
#[test]
fn the_fields_of_a_payload_place_its_blocks_and_ramps() {
    #[derive(Default)]
    struct Places {
        rate: u32,
        factor: u32,
        raw: Vec<u32>,
        /// The updates behind the first payload, and those of them whose
        /// payload or block has an offset.
        later: usize,
        offset: usize,
    }
    impl ObjectSink for Places {
        fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
            match event {
                ObjectEvent::Opened(config) => {
                    self.rate = config.sample_rate;
                    self.factor = config.block_offset_factor;
                }
                ObjectEvent::Metadata(m) => {
                    let timing = &m.payload.object_element().unwrap().timing;
                    // at the double rate the last bit of the offset is not read
                    let read = m.container_offset / self.factor * self.factor;
                    assert_eq!(
                        m.first_sample,
                        m.base_sample
                            + u64::from(read)
                            + u64::from(timing.sample_offset) * u64::from(self.factor)
                    );
                    let factor = u64::from(self.factor);
                    // a timeline of its own for each payload: what a payload
                    // repeats is an event of it too
                    let mut timeline = Timeline::default();
                    if self.factor == 2 {
                        timeline.set_truehd_rate(self.rate);
                    }
                    let mut updates = 0;
                    timeline.push_with_block(
                        m.payload,
                        m.base_sample,
                        u64::from(m.container_offset),
                        true,
                        |event, block, _| {
                            let block = timing.blocks[block];
                            let begins =
                                m.first_sample + 32 * u64::from(block.block_offset_factor) * factor;
                            let ramp = match &event.state {
                                ElementState::Bed(bed) => bed.ramp,
                                ElementState::Object(object) => object.ramp,
                            };
                            assert_eq!(event.sample_pos, begins);
                            assert_eq!(ramp, u32::from(block.ramp_duration) * self.factor);
                            updates += 1;
                            self.later += usize::from(m.base_sample > 0);
                            self.offset += usize::from(
                                timing.sample_offset > 0 && block.block_offset_factor > 0,
                            );
                        },
                    )?;
                    assert!(updates > 0);
                    self.raw.push(m.container_offset);
                }
                _ => {}
            }
            Ok(())
        }
    }
    let of = |bytes: &[u8]| {
        let mut places = Places::default();
        decode_object_reader(bytes, &ObjectStreamOptions::default(), &mut places).unwrap();
        assert!(places.later > 0);
        places
    };
    for rate in [48_000, 96_000] {
        let places = of(&truehd(rate, 21));
        assert_eq!((places.rate, places.factor), (rate, rate / 48_000));
        // the offset is told as the container has it
        assert_eq!(places.raw, [5; 21]);
        assert!(places.offset > 0);
    }
    // the same of JOC, the block of each group at another step
    let bytes = carrier::fixture(FIXTURE_512);
    let joc = carrier::joc_payloads(&bytes);
    let header = oadec_emdf::joc::JocHeader::parse(joc[0].as_ref().unwrap()).unwrap();
    let bytes = carrier::with_containers(&bytes, |group| {
        let mut spec = payload_spec(header.num_objects);
        let ElementBody::Object(object) = &mut spec.elements[0].body else {
            unreachable!("the payload is one of objects")
        };
        object.timing.blocks[0].offset_factor = group as u8 % 5 + 1;
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &spec.write().unwrap()),
            (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
        ]))
    })
    .unwrap();
    let places = of(&bytes);
    assert_eq!((places.factor, places.raw.len()), (1, joc.len()));
    assert!(places.offset > places.later / 2);
    // payloads that differ from one another, of both codings
    for scene in ["authored-scene.mlp", "authored-scene.ec3"] {
        let bytes = carrier::fixture(&format!("../oadec-cli/tests/fixtures/{scene}"));
        assert_eq!(of(&bytes).factor, 1, "{scene}");
    }
}

/// The id of a column leads to its events and not back, and there is none
/// for ISF and for an index past the last id.
#[test]
fn a_column_has_an_id_that_is_no_key() {
    let bed = |instance, channel| ObjectColumn::Bed { instance, channel }.element_id();
    let object = |index| ObjectColumn::Dynamic { index }.element_id();
    let (format, index) = (Some(0), 0);
    assert_eq!(ObjectColumn::Isf { format, index }.element_id(), None);
    assert_eq!(bed(0, BedChannel::LFE), Some(3));
    assert_eq!(bed(1, BedChannel::LFE), Some(3));
    assert_eq!((object(0), object(119)), (Some(10), Some(129)));
    assert_eq!(object(120), bed(0, BedChannel::Tfl));
    let last = u32::MAX as usize - 10;
    assert_eq!((object(last), object(last + 1)), (Some(u32::MAX), None));
    assert_eq!(object(usize::MAX), None);
}

/// Each timeline of the configuration is a new one, which has the payloads on
/// the clock of the PCM and gives their events the ids of the columns.
#[test]
fn the_timeline_of_a_configuration_places_the_events_of_its_columns() {
    #[derive(Default)]
    struct Places(Option<ObjectConfig>, usize);
    impl ObjectSink for Places {
        fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
            if let ObjectEvent::Opened(config) = event {
                self.0 = Some(config.clone());
            }
            let (ObjectEvent::Metadata(m), Some(config)) = (event, &self.0) else {
                return Ok(());
            };
            let mut timeline = config.timeline();
            let begins = |block: usize| {
                let timing = &m.payload.object_element().unwrap().timing;
                let steps = 32 * u64::from(timing.blocks[block].block_offset_factor);
                m.first_sample + steps * u64::from(config.block_offset_factor)
            };
            let mut ids = Vec::new();
            let offset = u64::from(m.container_offset);
            timeline.push_with_block(
                m.payload,
                m.base_sample,
                offset,
                false,
                |event, block, _| {
                    assert_eq!(event.sample_pos, begins(block));
                    if block == 0 {
                        ids.push(Some(event.id));
                    }
                },
            )?;
            let columns = config.columns.iter().map(ObjectColumn::element_id);
            assert!(columns.eq(ids));
            self.1 += 1;
            Ok(())
        }
    }
    let scene = |name: &str| carrier::fixture(&format!("../oadec-cli/tests/fixtures/{name}"));
    for bytes in [
        truehd(48_000, 21),
        truehd(96_000, 21),
        scene("authored-scene.mlp"),
        scene("authored-scene.ec3"),
    ] {
        let mut places = Places::default();
        decode_object_reader(&bytes[..], &ObjectStreamOptions::default(), &mut places).unwrap();
        assert!(places.1 > 10);
    }
}

/// A gap of a JOC stream is told with what was delivered until then, which is
/// behind its place: the synthesis holds samples back, and before the
/// programme opens the silence it begins with is not delivered yet. The place
/// is the base of the metadata of the group it names.
#[test]
fn a_joc_gap_is_told_behind_its_place() {
    let base_of = |out: &Capture, unit: u64| {
        let payload = out.payloads.iter().find(|p| p.0 == unit);
        payload.expect("metadata of the group behind the gap").2
    };
    let clean = carrier::fixture(FIXTURE_512);
    let groups = carrier::groups(&clean).unwrap();
    let (at, next) = (groups[9][0].0, groups[10][0].0);
    let junk = [&clean[..at], &[0x55; 333], &clean[at..]].concat();
    let cut = [&clean[..at], &clean[next..]].concat();
    for bytes in [junk, cut] {
        let (_, out) = read(&bytes, &[4096]);
        // the number is that of this decoder and no promise
        assert_eq!(out.gaps, [(9, 12_351, 9 * 1536)]);
        assert_eq!(base_of(&out, 9), 9 * 1536);
    }

    // cores that are concealed, and skipped bytes before the first group of a
    // programme: the last core has no frame behind it and is among the bytes
    let scene = fixture_of_other_objects();
    let mut core = scene[..carrier::groups(&scene).unwrap()[0][0].1.frame_bytes].to_vec();
    *core.last_mut().unwrap() ^= 1;
    let bytes = [&core.repeat(5)[..], &[0x55; 123], &scene].concat();
    let (_, out) = read(&bytes, &[4096]);
    let [(unit, 0, _)] = out.gaps[..] else {
        panic!("{:?}", out.gaps)
    };
    let told = |start: &str| out.events.iter().position(|e| e.starts_with(start));
    assert!(told("Finding(Gap") < told("Opened"));
    assert!(
        out.events[told("Finding(Gap").unwrap()].contains(&format!("bytes: {},", core.len() + 123))
    );
    assert_eq!((unit, base_of(&out, unit)), (4, 4 * 1536));
}

/// The place of a JOC gap is told where nothing else says it: before a group
/// without metadata, before the programme opens, before the group the delivery
/// stops at and behind silence that was left out. Behind the last group it is
/// the end of the delivery.
#[test]
fn r21_p8b_a_joc_gap_has_its_place() {
    const JUNK: [u8; 333] = [0x55; 333];
    let clean = carrier::fixture(FIXTURE_512);
    let at: Vec<usize> = (carrier::groups(&clean).unwrap().iter())
        .map(|group| group[0].0)
        .collect();
    let junk_at = |bytes: &[u8], at: usize| [&bytes[..at], &JUNK, &bytes[at..]].concat();

    // a group whose container says nothing of the objects
    let bare = carrier::with_containers(&clean, |group| {
        (group == 9).then(|| carrier::emdf_container(&[(2, &[0; 4])]))
    })
    .unwrap();
    let (_, out) = read(&junk_at(&bare, at[9]), &[4096]);
    assert!(out.payloads.iter().all(|p| p.0 != 9));
    assert_eq!(out.gaps, [(9, 12_351, 9 * 1536)]);

    // the group of another programme, which is not delivered
    let joc = carrier::joc_payloads(&clean);
    let changed = payload(1);
    let other = carrier::with_containers(&clean, |group| {
        (group == 3).then(|| {
            carrier::emdf_container(&[
                (PAYLOAD_ID_OAMD, &changed),
                (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
            ])
        })
    })
    .unwrap();
    let (end, out) = read(&junk_at(&other, at[3]), &[4096]);
    assert!(matches!(end, ObjectEnd::Stopped { .. }), "{end:?}");
    assert_eq!(out.gaps, [(3, 3 * 1536 - 256, 3 * 1536)]);

    // behind the last group
    let (_, out) = read(&junk_at(&clean, clean.len()), &[4096]);
    let (groups, all) = (at.len() as u64, at.len() as u64 * 1536 - 256);
    assert_eq!(out.gaps, [(groups, all, all)]);

    // damaged groups before the first of the programme, and more of them than
    // are held until it comes, which are silence ahead of a group; the last of
    // them is among the bytes left out
    let scene = fixture_of_other_objects();
    let groups = carrier::groups(&scene).unwrap();
    let mut core = scene[..groups[0][0].1.frame_bytes].to_vec();
    *core.last_mut().unwrap() ^= 1;
    let (_, out) = read(&[&core.repeat(5)[..], &JUNK, &scene].concat(), &[4096]);
    assert_eq!(out.gaps, [(4, 0, 4 * 1536)]);
    let (_, out) = read(&[&core.repeat(70)[..], &JUNK, &scene].concat(), &[4096]);
    assert_eq!(out.gaps, [(0, 0, 69 * 1536)]);
    assert_eq!(out.payloads[0].2, 69 * 1536);

    // silence without end, of which the most is left out
    let mut short = scene[..8].to_vec();
    short[2] &= !7;
    short[3] = 3;
    short[6..].fill(0);
    let kept = (192_096 + 1023 * 128) / 1536;
    let second = groups[2][0].0;
    let bytes = [&scene[..second], &short.repeat(1023)].concat();
    let third = bytes.len();
    let bytes = junk_at(&[&bytes, &scene[second..]].concat(), third);
    let (_, out) = read(&bytes, &[4096]);
    let [(unit, told, place)] = out.gaps[..] else {
        panic!("{:?}", out.gaps)
    };
    // no number is given to a group that is left out
    assert_eq!((unit, place), (2 + kept, (2 + kept) * 1536));
    assert!(told < place, "{told}");
}

/// Behind missing access units the samples are what was decoded, a burst with
/// them, which a decode to files mutes unless it is told to keep it. The loss
/// is told, and adds no samples.
#[test]
fn a_burst_after_a_loss_is_delivered_as_decoded() {
    let mut bytes = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.mlp");
    let unit = |bytes: &[u8], n: usize| {
        (0..n).fold(0, |at, _| {
            at + oadec_truehd::AuHeader::parse(&bytes[at..])
                .unwrap()
                .length_bytes()
        })
    };
    let sound = read(&bytes, &[4096]).1;
    let (from, to) = (unit(&bytes, 14), unit(&bytes, 15));
    bytes.drain(from..to);
    let (ObjectEnd::Complete(stats), out) = read(&bytes, &[4096]) else {
        panic!("a loss stopped the reader");
    };
    let columns = out.configuration.as_ref().unwrap().columns.len();
    assert_eq!(out.pcm.len(), sound.pcm.len() - 40 * columns);
    assert!(stats.errors > 0);
    assert!(
        out.events
            .iter()
            .any(|e| e.starts_with("Finding(Gap") && e.contains("bytes: 0, samples: Some(40),"))
    );
    // to the next restart header, that of unit 125, which is 124 now; from
    // there the decode to files lies later by what it fills the gap with
    let stretch = 14 * 40 * columns..124 * 40 * columns;
    let of = |on_burst| {
        let options = ObjectOptions {
            on_burst,
            ..ObjectOptions::default()
        };
        damf_pcm_with(&bytes, &format!("burst-{on_burst:?}"), &options)
    };
    let (kept, muted) = (of(Some(OnBurst::Keep)), of(None));
    assert!(out.pcm[..stretch.end] == kept[..stretch.end]);
    assert!(out.pcm[..stretch.start] == muted[..stretch.start]);
    assert!(out.pcm[stretch.clone()] != muted[stretch.clone()]);
    let quiet = |pcm: &[i32]| pcm[stretch.clone()].iter().filter(|&&s| s == 0).count();
    assert!(quiet(&muted) > quiet(&out.pcm));
}

/// A call delivers one section: the programme that follows a change is not
/// opened, whatever changes, though it would decode by itself.
#[test]
fn the_default_never_opens_a_second_section() {
    let joc = carrier::fixture(FIXTURE_512);
    let other = fixture_of_other_objects();
    for (first, second, reason) in [
        (
            truehd(48_000, 12),
            truehd(96_000, 12),
            ObjectStopReason::SampleRate,
        ),
        (joc, other, ObjectStopReason::JocMapping),
    ] {
        assert!(matches!(read(&second, &[4096]).0, ObjectEnd::Complete(_)));
        let (alone, told) = read(&first, &[4096]);
        let ObjectEnd::Complete(alone) = alone else {
            panic!("{alone:?}")
        };
        let (end, out) = read(&[first.clone(), second].concat(), &[4096]);
        let ObjectEnd::Stopped { stats, change, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(change.reason, reason);
        assert_eq!(change.offset, first.len() as u64);
        // the first section to its end, its last samples too
        assert_eq!(stats, alone);
        assert!(out.pcm == told.pcm);
        assert_eq!(out.events[..told.events.len()], told.events);
        let opened = out.events.iter().filter(|e| e.starts_with("Opened"));
        assert_eq!(opened.count(), 1);
    }
}

/// A finding on the second payload of a unit comes before the first payload
/// too: a receiver knows all that is said of a unit when its metadata begins.
#[test]
fn the_damage_of_a_later_payload_comes_before_the_first_of_its_unit() {
    let bytes = carrier::fixture(FIXTURE_512);
    let joc = carrier::joc_payloads(&bytes);
    let header = oadec_emdf::joc::JocHeader::parse(joc[2].as_ref().unwrap()).unwrap();
    let whole = payload(header.num_objects);
    let empty = Payload {
        elements: Vec::new(),
        ..Payload::dynamic(header.num_objects)
    }
    .write()
    .unwrap();
    let bytes = carrier::with_containers(&bytes, |group| {
        let second = if group == 2 { &empty } else { &whole };
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &whole),
            (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
            (PAYLOAD_ID_OAMD, second),
        ]))
    })
    .unwrap();
    let (end, out) = read(&bytes, &[4096]);
    assert!(matches!(end, ObjectEnd::Complete(_)), "{end:?}");
    let damage =
        "Finding(Damaged { unit: 2, count: 1, reason: \"incomplete OAMD payload\" })".to_owned();
    let told = out.events.iter().position(|e| *e == damage).unwrap();
    let of_the_unit = |ordinal: usize| {
        let start = format!("Metadata(OamdRef {{ unit: 2, ordinal: {ordinal},");
        out.events.iter().position(|e| e.starts_with(&start))
    };
    assert_eq!(
        (of_the_unit(0), of_the_unit(1)),
        (Some(told + 1), Some(told + 2))
    );
}

/// Takes what is said until a line holds `refused`, which cannot be written.
struct Deaf {
    refused: &'static str,
}

impl io::Write for Deaf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if String::from_utf8_lossy(buf).contains(self.refused) {
            return Err(io::Error::other("no one listens"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A remark on the units the writer holds last is said once the stream has
/// ended, and where it cannot be, the run fails with its output still open. A
/// DAMF set and an ADM file are kept as partial there as anywhere else: beside
/// the files of their names, which stay, and in the record of the run with
/// their length, for an input that ends inside a unit as for a whole one.
#[test]
fn an_output_whose_last_remark_cannot_be_said_is_partial() {
    const UNITS: usize = 30;
    let refused = "differs from the major sync";
    // of ten columns, and fewer units than the writer is handed at a time
    let bytes = truehd_with_layout(48_000, UNITS, 9);
    for cut in [0, 7] {
        let mut lengths = Vec::new();
        for (adm, names) in [
            (
                false,
                &["set.atmos", "set.atmos.metadata", "set.atmos.audio"][..],
            ),
            (true, &["set.wav"]),
        ] {
            let at = format!("cut {cut}, ADM {adm}");
            let source = Source::memory("unheard", bytes[..bytes.len() - cut].to_vec());
            let dir = std::env::temp_dir().join(format!(
                "oadec-r20-unheard-{cut}-{adm}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for name in names {
                std::fs::write(dir.join(name), b"old").unwrap();
            }
            let options = ObjectOptions {
                adm,
                ..ObjectOptions::default()
            };
            let said = &mut Deaf { refused };
            let e = decode_objects(&source, &dir.join("set"), &options, said)
                .expect_err("the remark is not written");
            assert!(format!("{e:#}").contains("no one listens"), "{at}: {e:#}");

            // the error says where the output is
            let kept: Vec<std::path::PathBuf> = names
                .iter()
                .map(|name| dir.join(name.replacen("set.", "set.partial.", 1)))
                .collect();
            let shown: Vec<_> = kept.iter().map(|path| path.display().to_string()).collect();
            let line = format!(
                "warning: the output is partial (the decode could not go on): {}",
                shown.join(" ")
            );
            assert_eq!(not_taken_back(&e), [line], "{at}");
            for (name, path) in names.iter().zip(&kept) {
                assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"old", "{at}");
                assert!(std::fs::metadata(path).unwrap().len() > 3, "{at}");
            }
            assert_eq!(
                std::fs::read_dir(&dir).unwrap().count(),
                2 * names.len(),
                "{at}"
            );

            // and so does the record, which has its length in seconds
            let told = source.record().delivery();
            assert_eq!(told.status, DeliveryStatus::Partial, "{at}");
            let files: Vec<_> = told.files.iter().map(|file| file.path.clone()).collect();
            assert_eq!(files, kept, "{at}");
            let seconds = told.samples as f64 / 48_000.0;
            assert!((told.seconds - seconds).abs() < 1e-9, "{at}: {told:?}");
            if !adm {
                // the rows of 24-bit samples the set holds
                let audio = std::fs::read(&kept[2]).unwrap();
                let columns = u32::from_be_bytes(audio[44..48].try_into().unwrap()) as usize;
                let rows = (audio.len() - 68) / (3 * columns);
                assert_eq!(told.samples, rows as u64, "{at}");
            }
            lengths.push(told.samples);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let units = if cut == 0 { UNITS } else { UNITS - 1 };
        assert_eq!(lengths[0], 40 * units as u64, "cut {cut}");
        assert_eq!(lengths[0], lengths[1], "cut {cut}");
    }
}

/// Silence the limit leaves out is told where it is missing, also behind the
/// last group, and is no gap: the sequence counter follows on over 1023
/// frames, one turn of it. The objects are those of the files.
#[test]
fn r21_p1_silence_left_out_is_told_and_is_no_gap() {
    let clean = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.ec3");
    let groups = carrier::groups(&clean).unwrap();
    let at = |n: usize| groups[n][0].0;
    let mut short = clean[..8].to_vec();
    short[2] &= !7;
    short[3] = 3;
    short[6..].fill(0);
    let damaged = short.repeat(1023);
    // 4.002 seconds and 128 samples for each of the frames of 1536
    let kept = |frames: u64| (192_096 + frames * 128) / 1536;
    for (name, bytes, sound, unit) in [
        (
            "middle",
            [&clean[..at(2)], &damaged, &clean[at(2)..at(8)]],
            8,
            2,
        ),
        ("end", [&clean[..at(2)], &damaged, &[]], 2, 2 + kept(1023)),
    ] {
        let bytes = bytes.concat();
        let (ObjectEnd::Complete(stats), out) = read(&bytes, &[343, 8192, 7]) else {
            panic!("{name}: the damage stopped the reader");
        };
        assert_eq!(stats.samples, (sound + kept(1023)) * 1536 - 256, "{name}");
        assert!(out.gaps.is_empty(), "{name}: {:?}", out.gaps);
        let of_event = |e: &String| -> u64 {
            let count = e.split("count: ").nth(1).unwrap();
            count.split(',').next().unwrap().parse().unwrap()
        };
        let told: Vec<_> = (out.events.iter())
            .filter(|e| e.contains("samples of silence left out"))
            .collect();
        let samples: u64 = told.iter().map(|e| of_event(e)).sum();
        assert_eq!(samples, (1023 - kept(1023)) * 1536, "{name}");
        let last = told.last().unwrap();
        assert!(
            last.contains(&format!("unit: {}", unit.max(2 + kept(1023)))),
            "{name}: {last}"
        );

        if name == "end" {
            continue; // the files are made alike
        }
        assert!(out.pcm == damf_pcm(&bytes, "silence"));
        let opts = oadec_engine::damf::Options::default();
        let source = Source::memory(name, bytes);
        let pcm = oadec_engine::eac3_objects::joc_pcm(&source, &opts).unwrap();
        assert_eq!(pcm.seq_gaps, 0, "{name}");
        assert_eq!(pcm.objects[0].len() as u64, stats.samples, "{name}");
    }
}
