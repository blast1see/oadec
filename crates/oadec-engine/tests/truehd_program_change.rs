//! Round 10, I1: the object programme a major sync declares changes, and
//! the Object Audio Metadata changes with it; and a configuration that
//! comes back to the first one.
//!
//! A stream of four substreams goes from twelve channels in the object
//! presentation to ten at a major sync, as two encodes of one layout laid
//! end to end do: the substream count, `substream_info` and the rate stay,
//! and what changes is what the major sync says of the 16-channel
//! presentation and what the payloads describe. The programme is the one
//! the major sync in force declares; a payload is judged against the
//! programme of the payloads since the last major sync that changed it,
//! and a programme the payloads change while every major sync declares the
//! same one is still a payload the object output cannot take.
//!
//! The streams are written by `oadec-synth`. Each access unit carries an
//! Evolution frame in its extra data with one payload written by
//! `oadec_synth::oamd`, and every checksum the frame reaches is written
//! again by [`oadec_truehd::repair_stream`]. Nothing is a real stream.

use std::io;

use oadec_engine::api::Source;
use oadec_engine::scan;
use oadec_engine::stream::{
    LayoutChange, PcmFrame, SinkResult, StreamEvent, StreamOptions, StreamSink, decode_reader,
};
use oadec_synth::bits::BitWriter;
use oadec_synth::oamd::{
    BlockTiming, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload, Ramp, SampleOffset,
    Timing, put_variable_bits,
};
use oadec_synth::recipe::Made;
use oadec_synth::signal::noise;
use oadec_synth::{Above, Coding, Family, Layout, Sixteen, Stream, UnitPlan};
use oadec_truehd::{AccessUnit, MajorSync, RuleId, StreamConfig};

/// Samples in an access unit of every stream here (48 kHz).
const SPA: usize = 40;

/// The object presentation, the one over all four substreams.
const OBJECTS: usize = 3;

/// Units of each part, and the unit the second part begins at.
const PART: usize = 32;

/// `FLAG_EVOLUTION_IN_EXTRA_DATA` of the major sync's `flags`: the extra
/// data of a unit is an Evolution frame.
const EVOLUTION: u16 = 0x1000;

/// The byte of an access unit at which the `flags` of its major sync
/// begin: behind the unit's header (4), the format sync (4), `format_info`
/// (4) and the signature (2).
const FLAGS_BYTE: usize = 4 + 4 + 4 + 2;

/// The access units of a written stream.
fn units(stream: &Stream) -> Vec<Vec<u8>> {
    cut(&stream.bytes, &stream.unit_offsets)
}

/// `bytes` cut where each access unit starts.
fn cut(bytes: &[u8], offsets: &[usize]) -> Vec<Vec<u8>> {
    let ends = offsets.iter().skip(1).copied().chain([bytes.len()]);
    offsets
        .iter()
        .zip(ends)
        .map(|(&start, end)| bytes[start..end].to_vec())
        .collect()
}

/// A stream of `units` access units of four substreams, 2 + 4 + 2 +
/// `objects` channels, whose major sync says that the 16-channel
/// presentation is of dynamic objects, and how many.
fn with_objects(objects: usize, seed: u64, units: usize) -> Made {
    let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
    layout.above = vec![Above::new(4), Above::new(2), Above::objects(objects)];
    let channels = 8 + objects;
    layout.sixteen = Some(Sixteen {
        channel_count: None,
        content_description: 0b100,
        lfe_only: false,
        assignment: 0,
        isf: 0,
        dynamic_object_count: (channels - 1) as u8,
    });
    let plain = |n: usize| vec![Coding::default(); n];
    let plan = UnitPlan::uniform(&[SPA], &plain(2))
        .over(UnitPlan::uniform(&[SPA], &plain(4)))
        .over(UnitPlan::uniform(&[SPA], &plain(2)))
        .over(UnitPlan::uniform(&[SPA], &plain(objects)));
    let n = units * SPA;
    Made {
        layout,
        plans: vec![plan; units],
        pcm: (0..channels as u64)
            .map(|ch| noise(n, 16, seed + ch))
            .collect(),
    }
}

/// The major sync of a unit, if it carries one.
fn sync_of(unit: &[u8]) -> Option<MajorSync> {
    AccessUnit::parse(unit, None).ok()?.0.major_sync
}

/// The dynamic objects the major sync of `unit` declares for the object
/// presentation.
fn declared_objects(unit: &[u8]) -> usize {
    let ms = sync_of(unit).expect("a major sync");
    let extra = ms.channel_meaning.extra.expect("a 16-channel presentation");
    assert!(!extra.has_isf());
    usize::from(extra.dynamic_objects())
}

/// A payload of `objects` dynamic objects and nothing else, every one of
/// them inactive in its one block: an object element the programme takes.
fn payload(objects: usize) -> Vec<u8> {
    let element = ObjectElement {
        timing: Timing {
            sample_offset: SampleOffset::Zero,
            blocks: vec![BlockTiming {
                offset_factor: 0,
                ramp: Ramp::Code(0),
            }],
        },
        reserved: None,
        objects: vec![vec![InfoBlock::inactive()]; objects],
    };
    Payload {
        elements: vec![ElementMd::new(ElementBody::Object(element))],
        ..Payload::dynamic(objects)
    }
    .write()
    .expect("the payload writes")
}

/// An Evolution frame of one Object Audio Metadata payload: version 0, key
/// 0, payload id 11 with no sample offset, duration, group or codec data
/// and the discard flag set, the end of the payloads, and a protection
/// word of one byte (TS 103 420 clause 8.2, the container of TS 102 366
/// Annex H).
fn evolution_frame(payload: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.put(2, 0);
    w.put(3, 0);
    w.put(5, 11);
    for _ in 0..4 {
        w.put_bool(false);
    }
    w.put_bool(true);
    put_variable_bits(&mut w, 8, 16, payload.len() as u64).expect("the size writes");
    w.put_bytes(payload);
    w.put(5, 0);
    w.put(2, 1);
    w.put(2, 0);
    w.put(8, 0);
    w.align(8);
    w.into_bytes()
}

/// The extra data that carries `frame` (TrueHD description section 4.8):
/// the header word, the frame's length word and the frame, zero padding to
/// a whole word, and the parity byte. The check nibble and the parity are
/// left for the repair.
fn extra_data(frame: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(frame.len() + 4);
    body.extend_from_slice(&(frame.len() as u16).to_be_bytes());
    body.extend_from_slice(frame);
    if (body.len() + 1) % 2 == 1 {
        body.push(0);
    }
    body.push(0);
    let mut extra = ((body.len() / 2) as u16).to_be_bytes().to_vec();
    extra.extend_from_slice(&body);
    extra
}

/// `units` with the Evolution flag set in every major sync and, in every
/// unit, an Evolution frame of one payload of the objects the major sync in
/// force declares, or of `objects(k)` where that gives a count for unit
/// `k`; every checksum written again.
fn with_payloads(units: &[Vec<u8>], objects: impl Fn(usize) -> Option<usize>) -> Vec<Vec<u8>> {
    let mut declared = 0;
    let carried: Vec<Vec<u8>> = units
        .iter()
        .enumerate()
        .map(|(k, unit)| {
            let mut unit = unit.clone();
            if sync_of(&unit).is_some() {
                declared = declared_objects(&unit);
                let flags = u16::from_be_bytes([unit[FLAGS_BYTE], unit[FLAGS_BYTE + 1]]);
                unit[FLAGS_BYTE..FLAGS_BYTE + 2]
                    .copy_from_slice(&(flags | EVOLUTION).to_be_bytes());
            }
            let n = objects(k).unwrap_or(declared);
            unit.extend_from_slice(&extra_data(&evolution_frame(&payload(n))));
            let words = (unit.len() / 2) as u16;
            assert!(words < 0x1000, "unit {k} is too long");
            let head = u16::from_be_bytes([unit[0], unit[1]]) & 0xF000;
            unit[..2].copy_from_slice(&(head | words).to_be_bytes());
            unit
        })
        .collect();
    let mut bytes = carried.concat();
    let (_, count) = oadec_truehd::repair_stream(&mut bytes);
    assert_eq!(count, carried.len(), "every unit repaired");
    let mut out = Vec::with_capacity(carried.len());
    let mut at = 0;
    for unit in &carried {
        out.push(bytes[at..at + unit.len()].to_vec());
        at += unit.len();
    }
    out
}

/// Twelve channels in the object presentation, then ten from unit
/// [`PART`] on, each part a stream of its own; the major syncs of both
/// declare one configuration, and the 16-channel presentation otherwise.
fn twelve_then_ten() -> Vec<Vec<u8>> {
    let twelve = units(&with_objects(4, 1, PART).stream().expect("it writes"));
    let ten = units(&with_objects(2, 101, PART).stream().expect("it writes"));
    let (a, b) = (sync_of(&twelve[0]).unwrap(), sync_of(&ten[0]).unwrap());
    let (a, b) = (
        StreamConfig::from_major_sync(&a).unwrap(),
        StreamConfig::from_major_sync(&b).unwrap(),
    );
    assert_eq!(a.incompatible_with(&b), None, "one configuration");
    assert_ne!(declared_objects(&twelve[0]), declared_objects(&ten[0]));
    [twelve, ten].concat()
}

/// How often each rule of `units` fired under `verify`.
fn fired(units: &[Vec<u8>]) -> Vec<(RuleId, u64)> {
    let scan = scan::scan_with(&Source::memory("stream", units.concat()), 0).expect("scanned");
    [
        RuleId::EvoOamdUnusable,
        RuleId::EvoProgramMismatch,
        RuleId::ConfigChanged,
    ]
    .into_iter()
    .map(|rule| (rule, scan.diag.tally.get(rule).map_or(0, |t| t.count)))
    .collect()
}

/// A sink that keeps nothing.
struct Nowhere;

impl StreamSink for Nowhere {
    fn event(&mut self, _: &StreamEvent) -> SinkResult {
        Ok(())
    }

    fn pcm(&mut self, _: PcmFrame<'_>) -> SinkResult {
        Ok(())
    }
}

/// The exit code of a decode of presentation `p` that splits at a change.
fn split_exit(units: &[Vec<u8>], p: usize) -> u8 {
    let mut options = StreamOptions::new("stream");
    options.pcm.presentation = Some(p);
    options.on_layout_change = Some(LayoutChange::Split);
    let end = decode_reader(
        Box::new(io::Cursor::new(units.concat())),
        options,
        &mut Nowhere,
    )
    .expect("decoded");
    end.findings.verdict().exit_code()
}

/// One programme from end to end, as the major syncs declare it: nothing to
/// say of the payloads, and the stream is clean.
#[test]
fn the_payloads_of_the_declared_programme_are_taken() {
    let units = with_payloads(&units(&with_objects(4, 1, PART).stream().unwrap()), |_| {
        None
    });
    assert_eq!(
        fired(&units),
        [
            (RuleId::EvoOamdUnusable, 0),
            (RuleId::EvoProgramMismatch, 0),
            (RuleId::ConfigChanged, 0)
        ]
    );
    assert_eq!(split_exit(&units, OBJECTS), 0);
}

/// The major sync at unit [`PART`] declares the programme of ten channels
/// and the payloads from there describe it: the change is named once, as
/// it was, and no payload after it is one the object output cannot take
/// or one that disagrees with the major sync. A decode that splits at the
/// change is clean, whichever presentation it writes; before, every payload
/// after the change was judged against the first programme, and the split
/// decode exited 7.
#[test]
fn a_programme_the_major_sync_changes_is_the_one_the_payloads_are_held_to() {
    let units = with_payloads(&twelve_then_ten(), |_| None);
    assert_eq!(
        fired(&units),
        [
            (RuleId::EvoOamdUnusable, 0),
            (RuleId::EvoProgramMismatch, 0),
            (RuleId::ConfigChanged, 1)
        ]
    );
    for p in [0, OBJECTS] {
        assert_eq!(split_exit(&units, p), 0, "presentation {p}");
    }
}

/// The payloads change the programme at unit [`PART`] and the major syncs
/// go on declaring the first: each payload of the other programme is still
/// one the object output cannot take, and disagrees with the major sync.
#[test]
fn a_programme_the_payloads_change_alone_is_still_refused() {
    let twelve = units(&with_objects(4, 1, 2 * PART).stream().unwrap());
    let first = declared_objects(&twelve[0]);
    let units = with_payloads(&twelve, |k| (k >= PART).then_some(first - 2));
    let after = PART as u64;
    assert_eq!(
        fired(&units),
        [
            (RuleId::EvoOamdUnusable, after),
            (RuleId::EvoProgramMismatch, after),
            (RuleId::ConfigChanged, 0)
        ]
    );
    assert_eq!(split_exit(&units, 0), 7);
}

/// The `config.changed` findings `verify` makes of `units`: the unit and
/// the message of each.
fn changes_named(units: &[Vec<u8>]) -> Vec<(u64, String)> {
    let scan = scan::scan_with(&Source::memory("stream", units.concat()), 0).expect("scanned");
    scan.diag
        .tally
        .get(RuleId::ConfigChanged)
        .map(|t| {
            t.listed
                .iter()
                .map(|f| (f.at.unit.expect("a unit"), f.message.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The units of `parts` laid end to end, and the unit each part begins at.
fn end_to_end(parts: &[Made]) -> (Vec<Vec<u8>>, Vec<usize>) {
    let mut all = Vec::new();
    let mut starts = Vec::new();
    for made in parts {
        starts.push(all.len());
        all.extend(units(&made.stream().expect("the recipe writes")));
    }
    (all, starts)
}

/// The units of `units` from `from` to `to` that carry a major sync.
fn syncs_in(units: &[Vec<u8>], from: usize, to: usize) -> Vec<u64> {
    (from..to)
        .filter(|&k| sync_of(&units[k]).is_some())
        .map(|k| k as u64)
        .collect()
}

/// 48 kHz, then 44.1 kHz, then 48 kHz again, the channels alike: every
/// major sync of the middle part differs from the first and is named, as
/// it always was, and the one that brings the first rate back is named
/// too, for what it changes of the major sync before it. It used to pass
/// unnamed: it differs from the first in nothing, and assigns no channel
/// otherwise.
#[test]
fn a_rate_that_comes_back_is_named() {
    use oadec_synth::recipe::find;
    let recipe = |name: &str| find(name).expect("a recipe").make();
    let (units, starts) = end_to_end(&[recipe("plain"), recipe("rate-44100"), recipe("plain")]);
    let named = changes_named(&units);
    let mut expected: Vec<u64> = syncs_in(&units, starts[1], starts[2]);
    expected.push(starts[2] as u64);
    assert_eq!(
        named.iter().map(|(unit, _)| *unit).collect::<Vec<_>>(),
        expected,
        "{named:?}"
    );
    let (_, back) = named.last().expect("the change back");
    assert!(
        back.contains("rate code 8 -> 0") && back.contains("back to the first major sync's"),
        "{back}"
    );
    assert!(
        named[..named.len() - 1]
            .iter()
            .all(|(_, what)| what.contains("rate code 0 -> 8") && !what.contains("back")),
        "{named:?}"
    );
}

/// Eight channels in three substreams, six in two, eight in three again
/// (`change-presentation`): the major sync that brings the three
/// substreams back is named for the substreams it brings back, as the
/// change away from them was, and not for the channels of the presentation
/// it brings back with them. The count is what it was.
#[test]
fn substreams_that_come_back_are_named_for_themselves() {
    let changed = oadec_synth::change::find_change("change-presentation")
        .expect("the change")
        .write()
        .expect("it writes");
    let units = cut(&changed.bytes, &changed.unit_offsets);
    let (b, c) = (changed.parts[1].first_unit, changed.parts[2].first_unit);
    let named = changes_named(&units);
    let mut expected = syncs_in(&units, b, c);
    expected.push(c as u64);
    assert_eq!(
        named.iter().map(|(unit, _)| *unit).collect::<Vec<_>>(),
        expected,
        "{named:?}"
    );
    let (_, back) = named.last().expect("the change back");
    assert_eq!(back, "substreams 2 -> 3, back to the first major sync's");
}
